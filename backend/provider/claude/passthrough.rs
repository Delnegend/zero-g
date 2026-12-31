//! Anthropic Messages pass-through for Claude Code and other Anthropic-format clients.
//!
//! Bodies are forwarded byte for byte with only the token swapped. Clients must send their
//! own Claude Code identity; the gateway adds none.

use std::pin::Pin;
use std::time::Duration;

use axum::body::{Body, BodyDataStream, Bytes};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Json, Response};
use futures_util::StreamExt;
use serde_json::{Value, json};

use super::upstream as client;
use crate::provider::registry::Provider;
use crate::provider::{common::request_identity::RequestIdentity, registry};
use crate::server::{AppState, settings::Permissions};

/// Fixed identifier and kind of the Claude provider.
const PROVIDER: &str = "claude";
/// Request headers that are never forwarded: credentials, hop-by-hop, and rebuilt ones.
const DROPPED: [&str; 14] = [
    "authorization",
    "x-api-key",
    "cookie",
    "host",
    "content-length",
    "connection",
    "transfer-encoding",
    "keep-alive",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "upgrade",
    // Compressed replies would hide token usage from request capture.
    "accept-encoding",
];

/// How long a streamed request may wait for Anthropic before the gateway starts the reply
/// itself. Proxies in front of the gateway, such as Cloudflare, give up after 100-120 s of
/// silence, so this stays well below that while letting quick refusals keep their real status.
const STREAM_GRACE: Duration = Duration::from_secs(20);
/// Gap between keep-alive comments while a started stream still waits for Anthropic.
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);
/// An SSE comment line, which event-stream clients ignore.
const KEEPALIVE: &[u8] = b": keep-alive\n\n";
/// Largest upstream error body turned into a stream error event.
const ERROR_BODY_LIMIT: usize = 64 * 1024;

/// Anthropic's error object for `status`.
fn error_body(status: StatusCode, message: &str) -> Value {
    let kind = match status.as_u16() {
        400 => "invalid_request_error",
        401 => "authentication_error",
        403 => "permission_error",
        404 => "not_found_error",
        413 => "request_too_large",
        429 => "rate_limit_error",
        _ => "api_error",
    };
    json!({"type": "error", "error": {"type": kind, "message": message}})
}

/// Anthropic-shaped error response, which Anthropic clients display verbatim.
pub(crate) fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(error_body(status, message))).into_response()
}

/// Client headers minus credentials, with the beta flags a subscription token needs.
fn upstream_headers(incoming: &HeaderMap) -> HeaderMap {
    let mut headers = HeaderMap::with_capacity(incoming.len());
    for (name, value) in incoming {
        if !DROPPED.contains(&name.as_str()) && name.as_str() != "anthropic-beta" {
            headers.append(name.clone(), value.clone());
        }
    }
    let mut betas: Vec<&str> = incoming
        .get_all("anthropic-beta")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .filter(|beta| !beta.is_empty())
        .collect();
    for beta in client::REQUIRED_BETAS {
        if !betas.contains(&beta) {
            betas.push(beta);
        }
    }
    if let Ok(value) = HeaderValue::from_str(&betas.join(",")) {
        headers.insert("anthropic-beta", value);
    }
    headers
        .entry("anthropic-version")
        .or_insert(HeaderValue::from_static("2023-06-01"));
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    headers
}

/// Forward an Anthropic Messages request to Anthropic with a stored subscription token.
pub(crate) async fn messages(
    state: &AppState,
    permissions: &Permissions,
    identity: Option<&RequestIdentity>,
    headers: &HeaderMap,
    path_and_query: &str,
    body: Bytes,
) -> Response {
    forward(
        state,
        permissions,
        identity,
        headers,
        &format!("{}{path_and_query}", client::API_ROOT),
        body,
    )
    .await
}

/// Extract the origin prefix before `/v1/` for catalog discovery.
fn origin(url: &str) -> &str {
    url.split_once("/v1/")
        .map_or(client::API_ROOT, |(prefix, _)| prefix)
}

/// Authorize, prepare, and send the request to `url`, streaming the reply back unchanged.
async fn forward(
    state: &AppState,
    permissions: &Permissions,
    identity: Option<&RequestIdentity>,
    headers: &HeaderMap,
    url: &str,
    body: Bytes,
) -> Response {
    if !permissions.providers.is_empty() && !permissions.providers.iter().any(|p| p == PROVIDER) {
        return error(
            StatusCode::FORBIDDEN,
            "Virtual key does not permit this provider",
        );
    }
    let provider = match registry::get(&state.settings.database, PROVIDER).await {
        Ok(Some(provider)) if provider.kind == PROVIDER => provider,
        Ok(_) => {
            return error(StatusCode::NOT_FOUND, "Claude provider is not configured");
        }
        Err(_) => {
            return error(StatusCode::INTERNAL_SERVER_ERROR, "Failed to load provider");
        }
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&body) else {
        return error(StatusCode::BAD_REQUEST, "Request body must be JSON");
    };
    let Some(model) = value.get("model").and_then(serde_json::Value::as_str) else {
        return error(StatusCode::BAD_REQUEST, "model is required");
    };
    if !permissions.allows_model(model) {
        return error(
            StatusCode::FORBIDDEN,
            "Model is not allowed for this virtual key",
        );
    }
    let streaming = value.get("stream").and_then(Value::as_bool) == Some(true);
    let reply = reply(
        state.clone(),
        provider,
        url.to_owned(),
        model.to_owned(),
        upstream_headers(headers),
        body,
        identity.cloned(),
    );
    if streaming {
        keep_alive(reply, STREAM_GRACE, KEEPALIVE_INTERVAL).await
    } else {
        reply.await
    }
}

/// Send the prepared request through the credential pool and shape Anthropic's answer.
async fn reply(
    state: AppState,
    provider: Provider,
    url: String,
    model: String,
    upstream_headers: HeaderMap,
    body: Bytes,
    identity: Option<RequestIdentity>,
) -> Response {
    let url = url.as_str();
    let attempt = client::first_accepted_at(
        &state.settings,
        &provider,
        origin(url),
        &model,
        |creds, _credential| {
            let headers = upstream_headers.clone();
            let body = body.clone();
            async move {
                client::forward(
                    &client::HTTP_CLIENT,
                    url,
                    &creds.access_token,
                    headers,
                    body,
                )
                .await
            }
        },
    )
    .await;
    match attempt {
        Ok((response, credential)) => {
            super::quota::record(&credential.id, response.headers());
            if response.status().is_success()
                && let Some(identity) = identity
            {
                identity.set_credential(&credential.id, &credential.name);
            }
            let wait = (response.status() == StatusCode::TOO_MANY_REQUESTS
                && !response.headers().contains_key("retry-after"))
            .then(|| crate::provider::common::cooldown::wait_for(response.headers()));
            let mut reply = crate::provider::openai::forward(response);
            if let Some(wait) = wait {
                let secs = crate::provider::common::cooldown::retry_after_secs(wait);
                if let Ok(value) = secs.to_string().parse() {
                    reply.headers_mut().insert("retry-after", value);
                }
            }
            reply
        }
        Err(client::Refusal::CoolingDown(wait)) => {
            let mut response = error(
                StatusCode::TOO_MANY_REQUESTS,
                "All Claude accounts are rate limited; retry after the Retry-After delay",
            );
            let secs = crate::provider::common::cooldown::retry_after_secs(wait);
            if let Ok(value) = secs.to_string().parse() {
                response.headers_mut().insert("retry-after", value);
            }
            response
        }
        Err(client::Refusal::Failed(status, message)) => error(status, &message),
    }
}

/// A reply that has not arrived yet.
type PendingReply = Pin<Box<dyn Future<Output = Response> + Send>>;

/// Where a started keep-alive stream is.
enum Phase {
    /// Still waiting for Anthropic; a comment goes out on every tick.
    Waiting(PendingReply, tokio::time::Interval),
    /// Relaying Anthropic's event stream unchanged.
    Relaying(BodyDataStream),
    /// Finished after a final error event.
    Done,
}

/// Return `reply` unchanged when it arrives within `grace`. Otherwise start a 200 event
/// stream at once and send SSE comments every `interval` until it does, so a fronting proxy
/// sees traffic instead of timing out. A late refusal becomes an Anthropic `error` event,
/// the same way Anthropic reports failures that happen mid-stream.
async fn keep_alive<F>(reply: F, grace: Duration, interval: Duration) -> Response
where
    F: Future<Output = Response> + Send + 'static,
{
    let mut reply: PendingReply = Box::pin(reply);
    if let Ok(response) = tokio::time::timeout(grace, &mut reply).await {
        return response;
    }
    // The first tick fires immediately, so the client gets bytes the moment headers go out.
    let ticks = tokio::time::interval(interval);
    let stream = futures_util::stream::unfold(Phase::Waiting(reply, ticks), advance);
    (
        [
            (header::CONTENT_TYPE, "text/event-stream"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        Body::from_stream(stream),
    )
        .into_response()
}

/// Produce the next chunk of a keep-alive stream.
async fn advance(phase: Phase) -> Option<(Result<Bytes, axum::Error>, Phase)> {
    match phase {
        Phase::Waiting(mut reply, mut ticks) => {
            tokio::select! {
                biased;
                response = &mut reply => {
                    if response.status().is_success() {
                        let mut data = response.into_body().into_data_stream();
                        data.next().await.map(|chunk| (chunk, Phase::Relaying(data)))
                    } else {
                        Some((Ok(error_event(response).await), Phase::Done))
                    }
                }
                _ = ticks.tick() => Some((Ok(Bytes::from_static(KEEPALIVE)), Phase::Waiting(reply, ticks))),
            }
        }
        Phase::Relaying(mut data) => data
            .next()
            .await
            .map(|chunk| (chunk, Phase::Relaying(data))),
        Phase::Done => None,
    }
}

/// Turn a refusal that arrived after the stream started into an Anthropic `error` event.
async fn error_event(response: Response) -> Bytes {
    let status = response.status();
    let retry_after = response
        .headers()
        .get(header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let body = axum::body::to_bytes(response.into_body(), ERROR_BODY_LIMIT)
        .await
        .unwrap_or_default();
    let mut value = serde_json::from_slice::<Value>(&body)
        .ok()
        .filter(|value| value.get("type").and_then(Value::as_str) == Some("error"))
        .unwrap_or_else(|| error_body(status, &format!("Anthropic returned HTTP {status}")));
    // The status line is already sent, so the retry delay travels in the message instead.
    if let Some(secs) = retry_after
        && let Some(Value::String(message)) = value.pointer_mut("/error/message")
    {
        *message = format!("{message} (retry after {secs} s)");
    }
    // Serializing compactly keeps the payload on the single `data:` line SSE requires.
    Bytes::from(format!("event: error\ndata: {value}\n\n"))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
