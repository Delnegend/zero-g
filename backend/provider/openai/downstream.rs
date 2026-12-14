use std::pin::Pin;
use std::task::{Context, Poll};

use axum::body::{Body, Bytes};
use axum::http::header;
use axum::response::Response;
use futures_util::Stream;
use serde_json::{Map, Value};

use crate::provider::common::request_identity::RequestIdentity;

/// Longest single SSE line buffered while scanning or stripping injected usage chunks.
const MAX_LINE_BYTES: usize = 256 * 1024;

/// Injects `stream_options.include_usage = true` for streaming chat requests on limited keys
/// when the caller did not already request usage.
///
/// Returns the forwarded body and whether `include_usage` was injected (meaning the downstream
/// response should strip the synthetic usage chunk before forwarding to the caller).
pub(crate) fn inject_stream_usage(body: Bytes, has_token_limit: bool) -> (Bytes, bool) {
    if !has_token_limit {
        return (body, false);
    }
    let Ok(mut value) = serde_json::from_slice::<Value>(&body) else {
        return (body, false);
    };
    let Some(object) = value.as_object_mut() else {
        return (body, false);
    };
    if object.get("stream").and_then(Value::as_bool) != Some(true) {
        return (body, false);
    }
    if object
        .get("stream_options")
        .and_then(|options| options.get("include_usage"))
        .and_then(Value::as_bool)
        == Some(true)
    {
        return (body, false);
    }
    match object.get_mut("stream_options") {
        Some(Value::Object(options)) => {
            options.insert("include_usage".into(), Value::Bool(true));
        }
        Some(Value::Null) | None => {
            let mut options = Map::new();
            options.insert("include_usage".into(), Value::Bool(true));
            object.insert("stream_options".into(), Value::Object(options));
        }
        Some(_) => return (body, false),
    }
    serde_json::to_vec(&value).map_or((body, false), |encoded| (Bytes::from(encoded), true))
}

/// Forward an upstream response to the caller.
pub(crate) fn forward(response: reqwest::Response) -> Response {
    forward_chat(response, false, None)
}

/// Forward an upstream response, optionally capturing and stripping injected SSE usage chunks.
pub(crate) fn forward_chat(
    response: reqwest::Response,
    strip_injected_usage: bool,
    identity: Option<RequestIdentity>,
) -> Response {
    let status = response.status();
    let headers = response.headers().clone();
    let is_sse = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split(';')
                .next()
                .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/event-stream"))
        });
    let body = if strip_injected_usage && status.is_success() && is_sse {
        Body::from_stream(StripUsageStream::new(response.bytes_stream(), identity))
    } else {
        Body::from_stream(response.bytes_stream())
    };
    let mut result = Response::new(body);
    *result.status_mut() = status;
    for (name, value) in &headers {
        if !matches!(
            name.as_str(),
            "connection"
                | "transfer-encoding"
                | "keep-alive"
                | "proxy-authenticate"
                | "proxy-authorization"
                | "te"
                | "trailer"
                | "upgrade"
        ) {
            result.headers_mut().append(name, value.clone());
        }
    }
    result
}

/// SSE filter that records upstream usage onto `RequestIdentity` and strips injected usage fields
/// so the client receives the exact wire shape it requested.
struct StripUsageStream<S> {
    /// Upstream byte stream.
    inner: Pin<Box<S>>,
    /// Current partial line buffer.
    line: Vec<u8>,
    /// Whether the current line exceeded `MAX_LINE_BYTES` and is being passed through directly.
    oversized: bool,
    /// Drop the single trailing blank line after removing a pure usage-only SSE event.
    skip_next_blank: bool,
    /// Request identity receiving captured token counts.
    identity: Option<RequestIdentity>,
    /// Whether upstream EOF has been reached and flushed.
    done: bool,
}

impl<S> StripUsageStream<S> {
    /// Wraps an upstream byte stream.
    fn new(inner: S, identity: Option<RequestIdentity>) -> Self {
        Self {
            inner: Box::pin(inner),
            line: Vec::new(),
            oversized: false,
            skip_next_blank: false,
            identity,
            done: false,
        }
    }

    /// Feeds incoming bytes line-by-line into `out`.
    fn push(&mut self, bytes: &[u8], out: &mut Vec<u8>) {
        for part in bytes.split_inclusive(|byte| *byte == b'\n') {
            let ended = part.ends_with(b"\n");
            if self.oversized {
                out.extend_from_slice(part);
                if ended {
                    self.oversized = false;
                    self.skip_next_blank = false;
                }
                continue;
            }
            if part.len() > MAX_LINE_BYTES.saturating_sub(self.line.len()) {
                out.extend_from_slice(&self.line);
                self.line.clear();
                out.extend_from_slice(part);
                self.skip_next_blank = false;
                if !ended {
                    self.oversized = true;
                }
                continue;
            }
            self.line.extend_from_slice(part);
            if ended {
                let line = std::mem::take(&mut self.line);
                self.process_line(&line, out);
            }
        }
    }

    /// Flushes any final unterminated line at EOF.
    fn finish(&mut self, out: &mut Vec<u8>) {
        if !self.line.is_empty() {
            let line = std::mem::take(&mut self.line);
            self.process_line(&line, out);
        }
    }

    /// Processes one complete SSE line, recording and stripping injected usage when present.
    fn process_line(&mut self, line: &[u8], out: &mut Vec<u8>) {
        if line == b"\n" || line == b"\r\n" || line.is_empty() {
            if self.skip_next_blank {
                self.skip_next_blank = false;
                return;
            }
            out.extend_from_slice(line);
            return;
        }
        self.skip_next_blank = false;
        if !line.starts_with(b"data:") {
            out.extend_from_slice(line);
            return;
        }
        let (content, ending) = line.strip_suffix(b"\r\n").map_or_else(
            || {
                line.strip_suffix(b"\n")
                    .map_or((line, b"".as_slice()), |stripped| {
                        (stripped, b"\n".as_slice())
                    })
            },
            |stripped| (stripped, b"\r\n".as_slice()),
        );
        let Ok(text) = std::str::from_utf8(content) else {
            out.extend_from_slice(line);
            return;
        };
        let payload = text.strip_prefix("data:").unwrap_or_default().trim();
        let Ok(mut value) = serde_json::from_str::<Value>(payload) else {
            out.extend_from_slice(line);
            return;
        };
        let Some(object) = value.as_object_mut() else {
            out.extend_from_slice(line);
            return;
        };
        match object.get("usage") {
            Some(Value::Object(usage)) => {
                let count = |field| usage.get(field).and_then(Value::as_i64);
                let input = count("prompt_tokens").or_else(|| count("input_tokens"));
                let output = count("completion_tokens").or_else(|| count("output_tokens"));
                if let Some(identity) = &self.identity {
                    identity.set_usage(input, output);
                }
                let has_error = object.get("error").is_some_and(|err| !err.is_null());
                let empty_choices = object
                    .get("choices")
                    .is_none_or(|choices| choices.as_array().is_some_and(Vec::is_empty));
                if !has_error && empty_choices {
                    self.skip_next_blank = true;
                    return;
                }
                object.remove("usage");
                if let Ok(encoded) = serde_json::to_string(&value) {
                    out.extend_from_slice(b"data: ");
                    out.extend_from_slice(encoded.as_bytes());
                    out.extend_from_slice(ending);
                } else {
                    out.extend_from_slice(line);
                }
            }
            Some(Value::Null) => {
                object.remove("usage");
                if let Ok(encoded) = serde_json::to_string(&value) {
                    out.extend_from_slice(b"data: ");
                    out.extend_from_slice(encoded.as_bytes());
                    out.extend_from_slice(ending);
                } else {
                    out.extend_from_slice(line);
                }
            }
            _ => out.extend_from_slice(line),
        }
    }
}

impl<S, E> Stream for StripUsageStream<S>
where
    S: Stream<Item = Result<Bytes, E>>,
{
    type Item = Result<Bytes, E>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.done {
            return Poll::Ready(None);
        }
        loop {
            match self.inner.as_mut().poll_next(cx) {
                Poll::Ready(Some(Ok(bytes))) => {
                    let mut out = Vec::with_capacity(bytes.len());
                    self.push(&bytes, &mut out);
                    if !out.is_empty() {
                        return Poll::Ready(Some(Ok(Bytes::from(out))));
                    }
                }
                Poll::Ready(Some(Err(err))) => return Poll::Ready(Some(Err(err))),
                Poll::Ready(None) => {
                    self.done = true;
                    let mut out = Vec::new();
                    self.finish(&mut out);
                    if !out.is_empty() {
                        return Poll::Ready(Some(Ok(Bytes::from(out))));
                    }
                    return Poll::Ready(None);
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use futures_util::StreamExt;

    #[test]
    fn inject_stream_usage_only_mutates_limited_streams_without_include_usage() {
        let streaming = Bytes::from_static(br#"{"model":"m","stream":true,"messages":[]}"#);
        let (unchanged, injected) = inject_stream_usage(streaming.clone(), false);
        assert!(!injected);
        assert_eq!(unchanged, streaming);

        let (modified, injected) = inject_stream_usage(streaming, true);
        assert!(injected);
        let parsed: Value = serde_json::from_slice(&modified).unwrap();
        assert_eq!(parsed["stream_options"]["include_usage"], true);

        let already = Bytes::from_static(
            br#"{"model":"m","stream":true,"stream_options":{"include_usage":true}}"#,
        );
        let (unchanged, injected) = inject_stream_usage(already.clone(), true);
        assert!(!injected);
        assert_eq!(unchanged, already);

        let explicit_false = Bytes::from_static(
            br#"{"model":"m","stream":true,"stream_options":{"include_usage":false}}"#,
        );
        let (modified, injected) = inject_stream_usage(explicit_false, true);
        assert!(injected);
        let parsed: Value = serde_json::from_slice(&modified).unwrap();
        assert_eq!(parsed["stream_options"]["include_usage"], true);

        let non_streaming = Bytes::from_static(br#"{"model":"m","stream":false}"#);
        let (_, injected) = inject_stream_usage(non_streaming, true);
        assert!(!injected);
    }

    #[tokio::test]
    async fn strip_usage_stream_captures_counts_and_strips_injected_chunks() {
        let chunks = vec![
            Ok::<_, std::io::Error>(Bytes::from_static(
                b"data: {\"id\":\"1\",\"choices\":[{\"delta\":{\"content\":\"hi\"}}],\"usage\":null}\n\n",
            )),
            Ok(Bytes::from_static(
                b"data: {\"id\":\"1\",\"choices\":[],\"usage\":{\"prompt_tokens\":14,\"completion_tokens\":6}}\n\n",
            )),
            Ok(Bytes::from_static(b"data: [DONE]\n\n")),
        ];
        let identity = RequestIdentity::default();
        let mut stream =
            StripUsageStream::new(futures_util::stream::iter(chunks), Some(identity.clone()));
        let mut collected = Vec::new();
        while let Some(chunk) = stream.next().await {
            collected.extend_from_slice(&chunk.unwrap());
        }
        let body = String::from_utf8(collected).unwrap();
        assert!(body.contains("\"content\":\"hi\""));
        assert!(!body.contains("\"usage\""));
        assert!(body.ends_with("data: [DONE]\n\n"));
        let snapshot = identity.snapshot();
        assert_eq!(snapshot.input_tokens, Some(14));
        assert_eq!(snapshot.output_tokens, Some(6));
    }

    #[tokio::test]
    async fn strip_usage_stream_preserves_choices_when_usage_shares_finish_chunk() {
        let chunks = vec![
            Ok::<_, std::io::Error>(Bytes::from_static(
                b"data: {\"id\":\"1\",\"choices\":[{\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":9,\"completion_tokens\":3}}\n\n",
            )),
            Ok(Bytes::from_static(b"data: [DONE]\n\n")),
        ];
        let identity = RequestIdentity::default();
        let mut stream =
            StripUsageStream::new(futures_util::stream::iter(chunks), Some(identity.clone()));
        let mut collected = Vec::new();
        while let Some(chunk) = stream.next().await {
            collected.extend_from_slice(&chunk.unwrap());
        }
        let body = String::from_utf8(collected).unwrap();
        assert!(body.contains("\"finish_reason\":\"stop\""));
        assert!(!body.contains("\"usage\""));
        let snapshot = identity.snapshot();
        assert_eq!(snapshot.input_tokens, Some(9));
        assert_eq!(snapshot.output_tokens, Some(3));
    }
}
