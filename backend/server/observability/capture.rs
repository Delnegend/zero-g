use std::time::Instant;

use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::Value;
use tracing::{error, warn};

use crate::provider::common::request_identity::RequestIdentity;

use super::logs::{CompressedBodies, insert};
use super::{LogEntry, now};
use crate::database::{Database, transaction_with_retry};

/// Maximum response bytes retained for a single log entry; stored zstd-compressed.
const RESPONSE_CAPTURE_LIMIT: usize = 100 * 1024 * 1024;
/// Longest single SSE line buffered while scanning a stream for token usage.
const USAGE_LINE_LIMIT: usize = 256 * 1024;

/// Capture POST request and response bodies for asynchronous logging.
#[allow(clippy::too_many_lines)]
pub(in crate::server) async fn capture(
    State(database): State<Database>,
    req: Request,
    next: Next,
) -> Response {
    if req.method() != Method::POST {
        return next.run(req).await;
    }
    let start = Instant::now();
    let path = req.uri().path().to_owned();
    let (mut parts, body) = req.into_parts();
    let identity = parts
        .extensions
        .get::<RequestIdentity>()
        .cloned()
        .unwrap_or_default();
    parts.extensions.insert(identity.clone());
    let body = match to_bytes(body, crate::server::inference::INFERENCE_BODY_LIMIT).await {
        Ok(body) => body,
        Err(err) if crate::server::body_over_limit(&err) => {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                axum::Json(crate::server::error_body(
                    "Request body too large",
                    "invalid_request_error",
                    Some("body_too_large"),
                )),
            )
                .into_response();
        }
        // Usually the client or a proxy in front of zero-g gave up mid-upload.
        Err(err) => {
            warn!("Request body was not fully received: {err}");
            return (
                StatusCode::BAD_REQUEST,
                axum::Json(crate::server::error_body(
                    "Request body was not fully received",
                    "invalid_request_error",
                    Some("body_incomplete"),
                )),
            )
                .into_response();
        }
    };
    // Defer extracting attacker-controlled content until authentication has succeeded.
    let response = next
        .run(Request::from_parts(parts, Body::from(body.clone())))
        .await;
    let authenticated = identity.snapshot().virtual_key_id.is_some();
    let (request_body, provider, model) = if authenticated {
        let request_body = String::from_utf8_lossy(&body).into_owned();
        let namespaced_model = serde_json::from_slice::<Value>(&body)
            .ok()
            .and_then(|v| v.get("model").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_default();
        let (provider, model) = if path.starts_with("/v1/messages") {
            // Anthropic clients send plain model names to the Claude pass-through.
            ("claude".to_owned(), namespaced_model)
        } else if let Some((provider, model)) = namespaced_model.split_once('/') {
            (provider.to_owned(), model.to_owned())
        } else {
            (String::new(), namespaced_model)
        };
        (request_body, provider, model)
    } else {
        (String::new(), String::new(), String::new())
    };
    let status = i64::from(response.status().as_u16());
    let is_sse = response
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split(';')
                .next()
                .is_some_and(|value| value.trim().eq_ignore_ascii_case("text/event-stream"))
        });
    // Hyper stops polling a sized body after its last byte, so end-of-stream never arrives.
    let expected_len = response
        .headers()
        .get(axum::http::header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    let (parts, body) = response.into_parts();
    let stream = FinalizeStream {
        inner: Box::pin(body.into_data_stream()),
        finish: Some(Box::new(
            move |bytes, completed, transport_failed, (stream_usage, stream_failed)| {
                // Anonymous responses can contain reflected request data as well.
                let response_body = if authenticated {
                    let mut text = String::from_utf8_lossy(&bytes).into_owned();
                    if text.len() > RESPONSE_CAPTURE_LIMIT {
                        let mut end = RESPONSE_CAPTURE_LIMIT;
                        while !text.is_char_boundary(end) {
                            end = end.saturating_sub(1);
                        }
                        text.truncate(end);
                    }
                    text
                } else {
                    String::new()
                };
                let body_usage = usage(&response_body);
                // Read late: a stream can pick its credential and observe hidden usage mid-stream.
                let identity = identity.snapshot();
                let (input_tokens, output_tokens) = (
                    stream_usage.0.or(body_usage.0).or(identity.input_tokens),
                    stream_usage.1.or(body_usage.1).or(identity.output_tokens),
                );
                let response_failed = stream_failed
                    || (!is_sse
                        && serde_json::from_str::<Value>(&response_body).is_ok_and(|value| {
                            value.get("object").and_then(Value::as_str) == Some("response")
                                && value.get("status").and_then(Value::as_str) == Some("failed")
                        }));
                // An error reply is final even if the client hangs up before its last byte.
                let status = if status < 400 && (response_failed || transport_failed) {
                    502
                } else if completed || status >= 400 {
                    status
                } else {
                    499
                };
                // Request bodies are large and only worth keeping to debug a failure.
                let request_body = if status >= 400 {
                    request_body
                } else {
                    String::new()
                };
                let log = LogEntry {
                    id: 0,
                    created_at: now(),
                    provider,
                    model,
                    path,
                    status,
                    latency_ms: i64::try_from(start.elapsed().as_millis()).unwrap_or(i64::MAX),
                    input_tokens,
                    output_tokens,
                    virtual_key_id: identity.virtual_key_id,
                    virtual_key_name: identity.virtual_key_name,
                    credential_id: identity.credential_id,
                    credential_name: identity.credential_name,
                    request_body: Some(request_body),
                    response_body: Some(response_body),
                };
                tokio::spawn(async move {
                    let bodies = match CompressedBodies::new(&log) {
                        Ok(bodies) => bodies,
                        Err(err) => {
                            error!("Could not compress request log bodies: {err}");
                            return;
                        }
                    };
                    let result = transaction_with_retry!(database, |mut tx| {
                        insert(&mut tx, &log, &bodies).await?;
                        if !log.path.starts_with("/v1/messages/count_tokens")
                            && let Some(key_id) = log.virtual_key_id.as_deref()
                        {
                            let total = log
                                .input_tokens
                                .unwrap_or(0)
                                .max(0)
                                .saturating_add(log.output_tokens.unwrap_or(0).max(0));
                            if total > 0 {
                                crate::server::settings::record_token_usage(
                                    &mut tx,
                                    key_id,
                                    total,
                                    log.created_at,
                                )
                                .await?;
                            }
                        }
                        tx.commit().await?;
                        Ok(())
                    });
                    if let Err(err) = result {
                        error!("Could not store request log: {err}");
                    }
                });
            },
        )),
        captured: Vec::new(),
        capture_body: authenticated,
        stream_usage: StreamUsage {
            is_sse,
            ..StreamUsage::default()
        },
        failed: false,
        expected_len,
        sent: 0,
    };
    Response::from_parts(parts, Body::from_stream(stream))
}

/// Callback receiving captured bytes and whether the response completed.
type Completion = Box<dyn FnOnce(Vec<u8>, bool, bool, ((Option<i64>, Option<i64>), bool)) + Send>;

/// Response stream that records bytes and finalizes on completion or drop.
struct FinalizeStream<S> {
    /// Wrapped response body stream.
    inner: std::pin::Pin<Box<S>>,
    /// One-shot completion callback.
    finish: Option<Completion>,
    /// Response bytes observed so far.
    captured: Vec<u8>,
    /// Only retain response content for authenticated requests.
    capture_body: bool,
    /// Bounded parser for usage events beyond the retained body prefix.
    stream_usage: StreamUsage,
    /// A stream error makes the response incomplete even if EOF follows.
    failed: bool,
    /// Declared `Content-Length`, if any.
    expected_len: Option<u64>,
    /// Response bytes passed on so far, including any beyond the capture limit.
    sent: u64,
}
impl<S, E> futures_util::Stream for FinalizeStream<S>
where
    S: futures_util::Stream<Item = Result<Bytes, E>>,
{
    type Item = Result<Bytes, E>;
    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        let result = self.inner.as_mut().poll_next(cx);
        if let std::task::Poll::Ready(Some(Ok(bytes))) = &result {
            self.sent = self
                .sent
                .saturating_add(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
        }
        match &result {
            std::task::Poll::Ready(Some(Ok(bytes))) if self.capture_body => {
                let remaining = RESPONSE_CAPTURE_LIMIT.saturating_sub(self.captured.len());
                if let Some(prefix) = bytes.get(..bytes.len().min(remaining)) {
                    self.captured.extend_from_slice(prefix);
                }
                self.stream_usage.push(bytes);
            }
            std::task::Poll::Ready(Some(Err(_))) => self.failed = true,
            std::task::Poll::Ready(None) => {
                if let Some(finish) = self.finish.take() {
                    let completed = !self.failed;
                    let stream_usage = self.stream_usage.finish();
                    finish(
                        std::mem::take(&mut self.captured),
                        completed,
                        self.failed,
                        stream_usage,
                    );
                }
            }
            _ => {}
        }
        result
    }
}
impl<S> Drop for FinalizeStream<S> {
    fn drop(&mut self) {
        if let Some(finish) = self.finish.take() {
            let stream_usage = self.stream_usage.finish();
            // Every declared byte went out, so the client got the whole reply.
            let completed = !self.failed && self.expected_len == Some(self.sent);
            finish(
                std::mem::take(&mut self.captured),
                completed,
                self.failed,
                stream_usage,
            );
        }
    }
}

/// Parse complete SSE data lines while limiting memory for oversized events.
#[derive(Default)]
struct StreamUsage {
    /// Bytes accumulated for the current SSE line.
    line: Vec<u8>,
    /// Whether the current line exceeded the capture limit.
    oversized: bool,
    /// Most recently observed input and output token counts.
    counts: (Option<i64>, Option<i64>),
    /// Parse failure events only for server-sent event responses.
    is_sse: bool,
    /// A terminal protocol error was observed after HTTP headers.
    failed: bool,
}

impl StreamUsage {
    /// Accumulate complete lines across response chunks.
    fn push(&mut self, bytes: &[u8]) {
        for part in bytes.split_inclusive(|byte| *byte == b'\n') {
            let content = part.strip_suffix(b"\n").unwrap_or(part);
            let newline = content.len() != part.len();
            if !self.oversized {
                if content.len() > USAGE_LINE_LIMIT.saturating_sub(self.line.len()) {
                    self.line.clear();
                    self.oversized = true;
                } else {
                    self.line.extend_from_slice(content);
                }
            }
            if newline {
                self.finish_line();
            }
        }
    }

    /// Extract usage from the current line and reset its buffer.
    fn finish_line(&mut self) {
        if !self.oversized
            && self.line.starts_with(b"data:")
            && let Ok(line) = std::str::from_utf8(&self.line)
        {
            let counts = usage(line);
            self.counts.0 = counts.0.or(self.counts.0);
            self.counts.1 = counts.1.or(self.counts.1);
            if self.is_sse {
                let data = line.strip_prefix("data:").unwrap_or_default().trim();
                if let Ok(value) = serde_json::from_str::<Value>(data) {
                    self.failed |= value.get("error").is_some_and(|error| !error.is_null())
                        || value.get("type").and_then(Value::as_str) == Some("response.failed")
                        || value.pointer("/response/status").and_then(Value::as_str)
                            == Some("failed");
                }
            }
        }
        self.line.clear();
        self.oversized = false;
    }

    /// Process the final unterminated line and return observed counts.
    fn finish(&mut self) -> ((Option<i64>, Option<i64>), bool) {
        self.finish_line();
        (self.counts, self.failed)
    }
}

/// Extract token counts from JSON or server-sent event response bodies.
fn usage(body: &str) -> (Option<i64>, Option<i64>) {
    let mut result = (None, None);
    for part in std::iter::once(body).chain(
        body.lines()
            .filter_map(|line| line.strip_prefix("data:").map(str::trim)),
    ) {
        if let Ok(json) = serde_json::from_str::<Value>(part) {
            let value = json
                .get("usage")
                .or_else(|| json.pointer("/response/usage"))
                .or_else(|| json.pointer("/message/usage"))
                // Anthropic token counting replies with a bare `{"input_tokens": n}`.
                .or_else(|| json.get("input_tokens").is_some().then_some(&json));
            if let Some(value) = value {
                let count = |field| value.get(field).and_then(Value::as_i64);
                // Anthropic reports cache reads and writes outside `input_tokens`.
                result.0 = count("input_tokens")
                    .map(|input| {
                        input
                            .saturating_add(count("cache_read_input_tokens").unwrap_or(0))
                            .saturating_add(count("cache_creation_input_tokens").unwrap_or(0))
                    })
                    .or_else(|| count("prompt_tokens"))
                    .or(result.0);
                result.1 = value
                    .get("output_tokens")
                    .or_else(|| value.get("completion_tokens"))
                    .and_then(Value::as_i64)
                    .or(result.1);
            }
        }
    }
    result
}

/// Request capture tests.
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::database::Database;
    use axum::{
        Router, middleware,
        routing::{get, post},
    };
    use futures_util::StreamExt;
    use tower::ServiceExt;

    /// Capture completed and abandoned responses through the HTTP routes.
    // Keep the completed and interrupted requests with their persisted results.
    #[allow(clippy::too_many_lines)]
    #[tokio::test]
    async fn capture_persists_complete_and_interrupted_responses() {
        let path =
            std::env::temp_dir().join(format!("zero-g-log-test-{}.db", uuid::Uuid::new_v4()));
        let database = Database::open(path.to_str().unwrap()).await.unwrap();
        let complete_body =
            r#"{"answer":"hello","usage":{"prompt_tokens":7,"completion_tokens":4}}"#;
        let partial_body =
            "data: {\"response\":{\"usage\":{\"input_tokens\":3,\"output_tokens\":5}}}\n\n";
        let (release, wait) = tokio::sync::oneshot::channel::<()>();
        let wait = std::sync::Arc::new(tokio::sync::Mutex::new(Some(wait)));
        let app = Router::new()
            .route("/complete", post(move || async move { complete_body }))
            .route(
                "/stream",
                post(move || {
                    let wait = wait.clone();
                    async move {
                        let receiver = wait.lock().await.take().unwrap();
                        let first = futures_util::stream::once(async move {
                            Ok::<_, std::convert::Infallible>(Bytes::from_static(
                                partial_body.as_bytes(),
                            ))
                        });
                        let remainder = futures_util::stream::once(async move {
                            let _ = receiver.await;
                            Ok::<_, std::convert::Infallible>(Bytes::from_static(
                                b"unexpected remainder",
                            ))
                        });
                        Body::from_stream(first.chain(remainder))
                    }
                }),
            )
            .route_layer(middleware::from_fn(
                |request: Request, next: Next| async move {
                    request
                        .extensions()
                        .get::<RequestIdentity>()
                        .unwrap()
                        .set_virtual_key("test", "test");
                    next.run(request).await
                },
            ))
            .route_layer(middleware::from_fn_with_state(database.clone(), capture))
            .route("/api/logs", get(super::super::logs))
            .with_state(database.clone());

        let request = |uri, body: &'static str| {
            Request::builder()
                .method(Method::POST)
                .uri(uri)
                .body(Body::from(body))
                .unwrap()
        };
        let complete_request = r#"{"model":"codex/model-a","input":"ordinary"}"#;
        let response = app
            .clone()
            .oneshot(request("/complete", complete_request))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            to_bytes(response.into_body(), usize::MAX).await.unwrap(),
            complete_body
        );

        let stream_request = r#"{"model":"claude/model-b","input":"stream"}"#;
        let response = app
            .clone()
            .oneshot(request("/stream", stream_request))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let mut body = response.into_body().into_data_stream();
        assert_eq!(body.next().await.unwrap().unwrap(), partial_body);
        drop(body);
        drop(release);

        let logs = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let response = app
                    .clone()
                    .oneshot(
                        Request::builder()
                            .uri("/api/logs")
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::OK);
                let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
                let dashboard: Value = serde_json::from_slice(&bytes).unwrap();
                if dashboard["logs"].as_array().unwrap().len() == 2 {
                    break dashboard["logs"].as_array().unwrap().clone();
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("both capture logs must be persisted");
        for (request, provider, model, route, status, response, input, output) in [
            (
                complete_request,
                "codex",
                "model-a",
                "/complete",
                200,
                complete_body,
                7,
                4,
            ),
            (
                stream_request,
                "claude",
                "model-b",
                "/stream",
                499,
                partial_body,
                3,
                5,
            ),
        ] {
            let summary = logs.iter().find(|log| log["path"] == route).unwrap();
            let log = super::super::logs::detail(&database, summary["id"].as_i64().unwrap())
                .await
                .unwrap()
                .unwrap();
            let log = serde_json::to_value(&log).unwrap();
            // Only failed requests keep their request body.
            assert_eq!(
                log["request_body"],
                if status >= 400 { request } else { "" }
            );
            assert_eq!(log["provider"], provider);
            assert_eq!(log["model"], model);
            assert_eq!(log["path"], route);
            assert_eq!(log["status"], status);
            assert_eq!(log["response_body"], response);
            assert_eq!(log["input_tokens"], input);
            assert_eq!(log["output_tokens"], output);
        }
        drop(app);
        drop(database);
        std::fs::remove_file(path).unwrap();
    }

    /// Concurrent and streamed requests retain only their own identity snapshots.
    #[allow(clippy::literal_string_with_formatting_args)]
    #[tokio::test]
    async fn capture_keeps_concurrent_identities_isolated() {
        let path =
            std::env::temp_dir().join(format!("zero-g-identity-test-{}.db", uuid::Uuid::new_v4()));
        let database = Database::open(path.to_str().unwrap()).await.unwrap();
        let app = Router::new()
            .route("/{id}", post(|axum::extract::Path(id): axum::extract::Path<String>,
                axum::Extension(identity): axum::Extension<RequestIdentity>| async move {
                if id != "anonymous" {
                    identity.set_virtual_key(&id, &format!("name-{id}"));
                    if id != "failed" && id != "late" {
                        identity.set_credential(&id, &format!("credential-{id}"));
                    }
                }
                tokio::task::yield_now().await;
                // "late" picks its credential mid-stream, as a kept-alive Claude stream does.
                Body::from_stream(futures_util::stream::once(async move {
                    if id == "late" {
                        identity.set_credential(&id, &format!("credential-{id}"));
                    }
                    Ok::<_, std::convert::Infallible>(Bytes::from_static(b"response"))
                }))
            }))
            .route_layer(middleware::from_fn_with_state(database.clone(), capture))
            .with_state(database.clone());
        let request = |id| {
            Request::builder()
                .method(Method::POST)
                .uri(format!("/{id}"))
                .body(Body::from("{}"))
                .unwrap()
        };
        let responses = tokio::join!(
            app.clone().oneshot(request("a")),
            app.clone().oneshot(request("b")),
            app.clone().oneshot(request("failed")),
            app.clone().oneshot(request("anonymous")),
            app.clone().oneshot(request("late"))
        );
        for response in <[_; 5]>::from(responses) {
            to_bytes(response.unwrap().into_body(), usize::MAX)
                .await
                .unwrap();
        }
        let logs = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let result = super::super::logs::query(
                    &database,
                    &super::super::filter::Filter::default(),
                    &super::super::logs::Page::default(),
                )
                .await
                .unwrap();
                if result.logs.len() == 5 {
                    break result.logs;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        for log in logs {
            let log = super::super::logs::detail(&database, log.id)
                .await
                .unwrap()
                .unwrap();
            let id = log.path.trim_start_matches('/');
            if id == "anonymous" {
                assert!(log.virtual_key_id.is_none());
                assert_eq!(log.request_body.as_deref(), Some(""));
                assert_eq!(log.response_body.as_deref(), Some(""));
                assert!(log.credential_id.is_none());
            } else {
                assert_eq!(log.virtual_key_id.as_deref(), Some(id));
                assert_eq!(
                    log.virtual_key_name.as_deref(),
                    Some(format!("name-{id}").as_str())
                );
                if id == "failed" {
                    assert!(log.credential_id.is_none());
                } else {
                    assert_eq!(log.credential_id.as_deref(), Some(id));
                    assert_eq!(
                        log.credential_name.as_deref(),
                        Some(format!("credential-{id}").as_str())
                    );
                }
            }
        }
        drop(app);
        drop(database);
        std::fs::remove_file(path).unwrap();
    }

    /// Captures are bounded without affecting forwarded chunks, errors or anonymous requests.
    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn capture_bounds_streams_and_redacts_anonymous_bodies() {
        let path =
            std::env::temp_dir().join(format!("zero-g-capture-limit-{}.db", uuid::Uuid::new_v4()));
        let database = Database::open(path.to_str().unwrap()).await.unwrap();
        let app = Router::new()
            .route("/{kind}", post(
                |axum::extract::Path(kind): axum::extract::Path<String>,
                 axum::Extension(identity): axum::Extension<RequestIdentity>| async move {
                    if kind != "anonymous" {
                        identity.set_virtual_key("id", "name");
                    }
                    if kind == "anonymous" {
                        let first = futures_util::stream::once(async {
                            Ok::<_, std::io::Error>(Bytes::from_static(b"reflected secret"))
                        });
                        return (StatusCode::UNAUTHORIZED, Body::from_stream(first.chain(futures_util::stream::pending()))).into_response();
                    }
                    if kind == "error" {
                        let chunks = vec![
                            Ok(Bytes::from_static(b"partial")),
                            Err(std::io::Error::other("upstream failed")),
                        ];
                        return Body::from_stream(futures_util::stream::iter(chunks)).into_response();
                    }
                    let mut first = vec![b'a'; RESPONSE_CAPTURE_LIMIT - 1];
                    first.extend_from_slice("€".as_bytes());
                    let chunks = vec![
                        Ok::<_, std::io::Error>(Bytes::from(first)),
                        Ok(Bytes::from_static(b"\ndata: {\"usage\":{\"input_")),
                        Ok(Bytes::from_static(b"tokens\":9,\"output_tokens\":4}}\n\n")),
                    ];
                    Body::from_stream(futures_util::stream::iter(chunks)).into_response()
                }
            ))
            .route_layer(middleware::from_fn_with_state(database.clone(), capture))
            .with_state(database.clone());
        let request = |kind| {
            Request::builder()
                .method(Method::POST)
                .uri(format!("/{kind}"))
                .body(Body::from(
                    r#"{"model":"evil/model","secret":"attacker payload"}"#,
                ))
                .unwrap()
        };

        let response = app.clone().oneshot(request("large")).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let forwarded = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert_eq!(
            &forwarded[..RESPONSE_CAPTURE_LIMIT - 1],
            vec![b'a'; RESPONSE_CAPTURE_LIMIT - 1]
        );
        assert!(
            forwarded.ends_with(b"data: {\"usage\":{\"input_tokens\":9,\"output_tokens\":4}}\n\n")
        );
        assert_eq!(
            &forwarded[RESPONSE_CAPTURE_LIMIT - 1..RESPONSE_CAPTURE_LIMIT + 2],
            "€".as_bytes()
        );

        let response = app.clone().oneshot(request("anonymous")).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let mut body = response.into_body().into_data_stream();
        assert_eq!(body.next().await.unwrap().unwrap(), "reflected secret");
        drop(body);

        let response = app.clone().oneshot(request("error")).await.unwrap();
        let mut body = response.into_body().into_data_stream();
        assert_eq!(body.next().await.unwrap().unwrap(), "partial");
        assert!(body.next().await.unwrap().is_err());
        assert!(body.next().await.is_none());
        let identity = RequestIdentity::default();
        identity.set_virtual_key("id", "name");
        let oversized = Request::builder()
            .method(Method::POST)
            .uri("/large")
            .extension(identity)
            .body(Body::from(vec![
                b'x';
                crate::server::inference::INFERENCE_BODY_LIMIT
                    + 1
            ]))
            .unwrap();
        let response = app.clone().oneshot(oversized).await.unwrap();
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let response_body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let error: Value = serde_json::from_slice(&response_body).unwrap();
        assert_eq!(error["error"]["message"], "Request body too large");
        assert_eq!(error["error"]["type"], "invalid_request_error");
        assert_eq!(error["error"]["code"], "body_too_large");

        drop(body);

        let logs = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let logs = super::super::logs::query(
                    &database,
                    &super::super::filter::Filter::default(),
                    &super::super::logs::Page::default(),
                )
                .await
                .unwrap()
                .logs;
                if logs.len() == 3 {
                    break logs;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let mut details = Vec::new();
        for log in logs {
            details.push(
                super::super::logs::detail(&database, log.id)
                    .await
                    .unwrap()
                    .unwrap(),
            );
        }
        let logs = details;
        let large = logs.iter().find(|log| log.path == "/large").unwrap();
        assert_eq!(large.status, 200);
        // A successful request does not keep its request body.
        assert_eq!(large.request_body.as_deref(), Some(""));
        let large_body = large.response_body.as_deref().unwrap();
        assert!(large_body.len() <= RESPONSE_CAPTURE_LIMIT);
        assert!(large_body.starts_with(&"a".repeat(RESPONSE_CAPTURE_LIMIT - 1)));
        assert_eq!(large.input_tokens, Some(9));
        assert_eq!(large.output_tokens, Some(4));
        let anonymous = logs.iter().find(|log| log.path == "/anonymous").unwrap();
        // The 401 is logged as 401 even though the client dropped the unfinished body.
        assert_eq!(anonymous.status, 401);
        assert_eq!(anonymous.request_body.as_deref(), Some(""));
        assert_eq!(anonymous.response_body.as_deref(), Some(""));
        assert_eq!(anonymous.provider, "");
        assert_eq!(anonymous.model, "");
        let error = logs.iter().find(|log| log.path == "/error").unwrap();
        assert_eq!(error.status, 502);
        // A failed request keeps its request body for debugging.
        assert_eq!(
            error.request_body.as_deref(),
            Some(r#"{"model":"evil/model","secret":"attacker payload"}"#)
        );
        assert_eq!(error.response_body.as_deref(), Some("partial"));
        assert!(error.input_tokens.is_none());
        assert!(error.output_tokens.is_none());
        drop(app);
        drop(database);
        std::fs::remove_file(path).unwrap();
    }

    /// Semantic stream failures are logged as gateway failures after HTTP 200 headers.
    #[tokio::test]
    async fn capture_records_stream_failure_without_changing_wire_status() {
        let path =
            std::env::temp_dir().join(format!("zero-g-failure-log-{}.db", uuid::Uuid::new_v4()));
        let database = Database::open(path.to_str().unwrap()).await.unwrap();
        let app = Router::new()
            .route("/stream", post(|| async {
                ([(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                    "data: {\"type\":\"response.failed\",\"response\":{\"status\":\"failed\",\"error\":{\"message\":\"upstream failed\"}}}\n\n")
            }))
            .route_layer(middleware::from_fn(|request: Request, next: Next| async move {
                request.extensions().get::<RequestIdentity>().unwrap().set_virtual_key("test", "test");
                next.run(request).await
            }))
            .route_layer(middleware::from_fn_with_state(database.clone(), capture))
            .with_state(database.clone());
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/stream")
                    .body(Body::from(r#"{"model":"codex/gpt-6.1-terra"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert!(
            std::str::from_utf8(&body)
                .unwrap()
                .contains("upstream failed")
        );
        let logs = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let logs = super::super::logs::query(
                    &database,
                    &super::super::filter::Filter::default(),
                    &super::super::logs::Page::default(),
                )
                .await
                .unwrap()
                .logs;
                if !logs.is_empty() {
                    break logs;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(serde_json::to_value(&logs[0]).unwrap()["status"], 502);
        drop(app);
        drop(database);
        std::fs::remove_file(path).unwrap();
    }

    /// An upload cut short is reported as an incomplete body, not as too large.
    #[tokio::test]
    async fn capture_reports_interrupted_upload_as_incomplete() {
        let database = Database::open(":memory:").await.unwrap();
        let app = Router::new()
            .route("/v1/messages", post(|| async { "unreachable" }))
            .route_layer(middleware::from_fn_with_state(database.clone(), capture))
            .with_state(database);
        let chunks = futures_util::stream::iter([
            Ok(Bytes::from_static(b"{\"model\":")),
            Err(std::io::Error::other("connection reset")),
        ]);
        let response = app
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/v1/messages")
                    .body(Body::from_stream(chunks))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(body["error"]["code"], "body_incomplete");
    }

    /// Over a real socket, a sized reply is logged as complete once every declared byte is
    /// sent, and as 499 when the client hangs up first. Hyper stops polling a body once its
    /// `Content-Length` bytes are written, so the end-of-stream signal never comes.
    #[allow(clippy::too_many_lines)]
    #[tokio::test]
    async fn capture_logs_sized_replies_over_socket_by_bytes_sent() {
        let path =
            std::env::temp_dir().join(format!("zero-g-sized-test-{}.db", uuid::Uuid::new_v4()));
        let database = Database::open(path.to_str().unwrap()).await.unwrap();
        let reply = r#"{"input_tokens":1356}"#;
        let app = Router::new()
            .route(
                "/v1/messages/count_tokens",
                post(move || async move {
                    // Same shape as a forwarded upstream reply: streamed body, upstream size.
                    let chunk = futures_util::stream::once(async move {
                        Ok::<_, std::convert::Infallible>(Bytes::from_static(reply.as_bytes()))
                    });
                    Response::builder()
                        .header(axum::http::header::CONTENT_TYPE, "application/json")
                        .header(axum::http::header::CONTENT_LENGTH, reply.len())
                        .body(Body::from_stream(chunk))
                        .unwrap()
                }),
            )
            .route(
                "/cut",
                post(move || async move {
                    // Declares twice what it sends, then stalls until the client gives up.
                    let chunk = futures_util::stream::once(async move {
                        Ok::<_, std::convert::Infallible>(Bytes::from_static(reply.as_bytes()))
                    })
                    .chain(futures_util::stream::pending());
                    Response::builder()
                        .header(axum::http::header::CONTENT_TYPE, "application/json")
                        .header(axum::http::header::CONTENT_LENGTH, reply.len() * 2)
                        .body(Body::from_stream(chunk))
                        .unwrap()
                }),
            )
            .route_layer(middleware::from_fn(
                |request: Request, next: Next| async move {
                    request
                        .extensions()
                        .get::<RequestIdentity>()
                        .unwrap()
                        .set_virtual_key("test", "test");
                    next.run(request).await
                },
            ))
            .route_layer(middleware::from_fn_with_state(database.clone(), capture))
            .route("/api/logs", get(super::super::logs))
            .with_state(database.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(axum::serve(listener, app.clone()).into_future());

        let client = reqwest::Client::new();
        let request_body = r#"{"model":"claude-opus-5-5","messages":[]}"#;
        let response = client
            .post(format!("http://{address}/v1/messages/count_tokens"))
            .body(request_body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.text().await.unwrap(), reply);
        let mut response = client
            .post(format!("http://{address}/cut"))
            .body(request_body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.chunk().await.unwrap().unwrap(), reply);
        // Dropping the client closes its connection mid-reply.
        drop(response);
        drop(client);

        let logs = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let response = app
                    .clone()
                    .oneshot(
                        Request::builder()
                            .uri("/api/logs")
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
                let dashboard: Value = serde_json::from_slice(&bytes).unwrap();
                if dashboard["logs"].as_array().unwrap().len() == 2 {
                    break dashboard["logs"].as_array().unwrap().clone();
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("both request logs must be persisted");
        for (route, status) in [("/v1/messages/count_tokens", 200), ("/cut", 499)] {
            let id = logs.iter().find(|log| log["path"] == route).unwrap()["id"]
                .as_i64()
                .unwrap();
            let log = super::super::logs::detail(&database, id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(log.status, status, "{route}");
            assert_eq!(log.input_tokens, Some(1356), "{route}");
        }
        server.abort();
        drop(database);
        std::fs::remove_file(path).unwrap();
    }

    /// Failure detection handles fragmented events without treating normal text as errors.
    #[test]
    fn detects_fragmented_stream_failures() {
        let mut stream = StreamUsage {
            is_sse: true,
            ..StreamUsage::default()
        };
        stream.push(b"data: {\"error\":");
        stream.push(b"{\"message\":\"failure\"}}\n\n");
        assert!(stream.finish().1);
        let mut stream = StreamUsage {
            is_sse: true,
            ..StreamUsage::default()
        };
        stream.push(b"data: {\"choices\":[{\"delta\":{\"content\":\"error\"}}]}\n\n");
        assert!(!stream.finish().1);
    }

    /// Read usage counts from JSON and streaming responses.
    #[test]
    fn extracts_usage_from_streamed_and_nonstreamed_responses() {
        assert_eq!(
            usage(r#"{"usage":{"prompt_tokens":7,"completion_tokens":4}}"#),
            (Some(7), Some(4))
        );
        assert_eq!(
            usage("data: {\"response\":{\"usage\":{\"input_tokens\":3,\"output_tokens\":5}}}\n\n"),
            (Some(3), Some(5))
        );
        // Anthropic streams input at message start and output at message delta, with cache
        // tokens reported separately from `input_tokens`.
        let anthropic = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":3,\"cache_read_input_tokens\":100,\"cache_creation_input_tokens\":20,\"output_tokens\":1}}}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":42}}\n\n",
        );
        assert_eq!(usage(anthropic), (Some(123), Some(42)));
        assert_eq!(usage(r#"{"input_tokens":1356}"#), (Some(1356), None));
        let mut stream = StreamUsage::default();
        stream.push(anthropic.as_bytes());
        assert_eq!(stream.finish().0, (Some(123), Some(42)));
    }
}
