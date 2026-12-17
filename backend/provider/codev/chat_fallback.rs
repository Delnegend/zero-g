//! Fallback translation from `OpenAI` Responses API requests to `CoDev`'s
//! `/v1/chat/completions` endpoint when image inputs are present.
//!
//! `CoDev`'s `/v1/responses` router only accepts `input_text` and `output_text`
//! content parts and silently turns `input_image` / `image_url` into
//! `{"type":"unknown"}`, which vLLM rejects with HTTP 400. `CoDev`'s
//! `/v1/chat/completions` supports `image_url` natively in both user and tool
//! messages along with `reasoning_content` and tool calling.

use std::collections::BTreeMap;

use axum::body::Bytes;
use axum::http::{HeaderMap, Method};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;

use crate::provider::common::request_identity::RequestIdentity;
use crate::provider::common::stream::SseRawLineDecoder;
use crate::provider::common::translation::{self, Event};
use crate::provider::{openai, registry::Provider};
use crate::server::settings::SettingsStore;

/// Translated chat completion request ready to forward to `CoDev`.
struct ChatFallback {
    /// Model name echoed in translated Responses output.
    model: String,
    /// Whether the caller requested SSE streaming.
    stream: bool,
    /// Serialized `/v1/chat/completions` request body.
    body: Bytes,
}

/// Accumulated fields for an assistant turn built from adjacent Responses items.
#[derive(Default)]
struct PendingAssistant {
    /// Reasoning text gathered from preceding `reasoning` items.
    reasoning: Vec<String>,
    /// Assistant message text, if present.
    content: Option<Value>,
    /// Tool calls emitted during this assistant turn.
    tool_calls: Vec<Value>,
}

impl PendingAssistant {
    /// Returns whether any assistant field has been accumulated.
    const fn is_empty(&self) -> bool {
        self.reasoning.is_empty() && self.content.is_none() && self.tool_calls.is_empty()
    }

    /// Flushes accumulated assistant state into `messages` and resets it.
    fn flush(&mut self, messages: &mut Vec<Value>) {
        if self.is_empty() {
            return;
        }
        let mut msg = Map::new();
        msg.insert("role".into(), Value::String("assistant".into()));
        let content = self.content.take().unwrap_or(Value::Null);
        msg.insert("content".into(), content);
        if !self.reasoning.is_empty() {
            msg.insert(
                "reasoning_content".into(),
                Value::String(std::mem::take(&mut self.reasoning).join("\n")),
            );
        }
        if !self.tool_calls.is_empty() {
            msg.insert(
                "tool_calls".into(),
                Value::Array(std::mem::take(&mut self.tool_calls)),
            );
        }
        messages.push(Value::Object(msg));
    }
}

/// Incremental tool call assembled from streaming chat completion deltas.
#[derive(Default)]
struct StreamToolCall {
    /// Tool call identifier.
    id: String,
    /// Function name.
    name: String,
    /// Accumulated JSON argument text.
    arguments: String,
}

/// Returns whether a Responses request body contains image parts that `CoDev`'s
/// `/v1/responses` router cannot parse.
pub(crate) fn needs_chat_fallback(body: &[u8]) -> bool {
    let Ok(request) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    let Some(items) = request.get("input").and_then(Value::as_array) else {
        return false;
    };
    items.iter().any(item_has_image)
}

/// Returns whether one Responses input item contains an image content part.
fn item_has_image(item: &Value) -> bool {
    let parts = match item.get("type").and_then(Value::as_str) {
        Some("function_call_output") => item.get("output").and_then(Value::as_array),
        Some("message") | None => item.get("content").and_then(Value::as_array),
        Some(_) => None,
    };
    parts.is_some_and(|parts| {
        parts.iter().any(|part| {
            matches!(
                part.get("type").and_then(Value::as_str),
                Some("input_image" | "image_url")
            )
        })
    })
}

/// Routes a multimodal Responses request through `CoDev`'s `/v1/chat/completions`
/// endpoint and translates the upstream reply back into Responses format.
pub(crate) async fn handle(
    settings: &SettingsStore,
    provider: &Provider,
    query: Option<&str>,
    headers: &HeaderMap,
    body: Bytes,
    identity: Option<&RequestIdentity>,
) -> Response {
    let Some(fallback) = build_chat_request(&body) else {
        return match super::send(
            settings,
            provider,
            "responses",
            query,
            Method::POST,
            headers,
            Some(body),
            identity,
        )
        .await
        {
            Ok(response) => openai::forward(response),
            Err(error) => error.into_response(),
        };
    };

    let response = match super::send(
        settings,
        provider,
        "chat/completions",
        query,
        Method::POST,
        headers,
        Some(fallback.body),
        identity,
    )
    .await
    {
        Ok(response) => response,
        Err(error) => return error.into_response(),
    };

    if !response.status().is_success() {
        return openai::forward(response);
    }

    let (tx, rx) = mpsc::channel(32);
    if fallback.stream {
        tokio::spawn(consume_chat_stream(response, tx));
    } else {
        tokio::spawn(consume_chat_json(response, tx));
    }

    translation::respond(
        rx,
        fallback.model,
        fallback.stream,
        true,
        false,
        identity.cloned(),
    )
    .await
}

/// Converts a Responses request JSON body into a `CoDev` `/v1/chat/completions` request.
fn build_chat_request(body: &[u8]) -> Option<ChatFallback> {
    let request = serde_json::from_slice::<Value>(body).ok()?;
    let object = request.as_object()?;
    let model = object.get("model")?.as_str()?.to_owned();
    let stream = object
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut messages = Vec::new();
    if let Some(instructions) = object
        .get("instructions")
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
    {
        messages.push(json!({"role": "system", "content": instructions}));
    }

    match object.get("input") {
        Some(Value::String(prompt)) if !prompt.trim().is_empty() => {
            messages.push(json!({"role": "user", "content": prompt}));
        }
        Some(Value::Array(items)) => convert_input_items(items, &mut messages),
        _ => {}
    }

    let mut chat = Map::new();
    chat.insert("model".into(), Value::String(model.clone()));
    chat.insert("messages".into(), Value::Array(messages));
    chat.insert("stream".into(), Value::Bool(stream));
    if stream {
        chat.insert("stream_options".into(), json!({"include_usage": true}));
    }

    if let Some(max_tokens) = object.get("max_output_tokens").filter(|v| !v.is_null()) {
        chat.insert("max_tokens".into(), max_tokens.clone());
    }
    if let Some(effort) = object
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .or_else(|| request.pointer("/reasoning/effort").and_then(Value::as_str))
    {
        chat.insert("reasoning_effort".into(), Value::String(effort.to_owned()));
    }
    if let Some(tools) = object.get("tools").and_then(Value::as_array) {
        let converted: Vec<Value> = tools.iter().filter_map(convert_tool).collect();
        if !converted.is_empty() {
            chat.insert("tools".into(), Value::Array(converted));
        }
    }
    if let Some(choice) = object.get("tool_choice").filter(|v| !v.is_null()) {
        chat.insert("tool_choice".into(), convert_tool_choice(choice));
    }
    for key in [
        "temperature",
        "top_p",
        "presence_penalty",
        "frequency_penalty",
        "stop",
        "parallel_tool_calls",
        "seed",
    ] {
        if let Some(value) = object.get(key).filter(|v| !v.is_null()) {
            chat.insert(key.into(), value.clone());
        }
    }

    let encoded = serde_json::to_vec(&Value::Object(chat)).ok()?;
    Some(ChatFallback {
        model,
        stream,
        body: Bytes::from(encoded),
    })
}

/// Converts Responses input items into Chat Completions messages, merging adjacent
/// reasoning, assistant text, and tool calls into single assistant turns.
fn convert_input_items(items: &[Value], messages: &mut Vec<Value>) {
    let mut pending = PendingAssistant::default();
    for item in items {
        let Some(object) = item.as_object() else {
            continue;
        };
        match object.get("type").and_then(Value::as_str) {
            Some("reasoning") => {
                if !pending.tool_calls.is_empty() || pending.content.is_some() {
                    pending.flush(messages);
                }
                if let Some(text) = extract_reasoning_text(object) {
                    pending.reasoning.push(text);
                }
            }
            Some("function_call") => {
                let call_id = object
                    .get("call_id")
                    .or_else(|| object.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let name = object
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let arguments = match object.get("arguments") {
                    Some(Value::String(raw)) => raw.clone(),
                    Some(other) => other.to_string(),
                    None => "{}".to_owned(),
                };
                pending.tool_calls.push(json!({
                    "id": call_id,
                    "type": "function",
                    "function": {"name": name, "arguments": arguments}
                }));
            }
            Some("function_call_output") => {
                pending.flush(messages);
                let call_id = object
                    .get("call_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let content = convert_tool_output(object.get("output"));
                messages.push(json!({
                    "role": "tool",
                    "tool_call_id": call_id,
                    "content": content
                }));
            }
            Some("message") | None => {
                let role = object.get("role").and_then(Value::as_str).unwrap_or("user");
                let content = convert_message_content(object.get("content"));
                if role == "assistant" {
                    if !pending.tool_calls.is_empty() || pending.content.is_some() {
                        pending.flush(messages);
                    }
                    pending.content = Some(content);
                    if let Some(tool_calls) = object.get("tool_calls").and_then(Value::as_array) {
                        pending.tool_calls.extend(tool_calls.iter().cloned());
                    }
                } else {
                    pending.flush(messages);
                    let mut msg = Map::new();
                    msg.insert("role".into(), Value::String(role.to_owned()));
                    msg.insert("content".into(), content);
                    if let Some(name) = object.get("name").and_then(Value::as_str) {
                        msg.insert("name".into(), Value::String(name.to_owned()));
                    }
                    if let Some(tool_call_id) = object.get("tool_call_id").and_then(Value::as_str) {
                        msg.insert(
                            "tool_call_id".into(),
                            Value::String(tool_call_id.to_owned()),
                        );
                    }
                    messages.push(Value::Object(msg));
                }
            }
            Some(_) => {}
        }
    }
    pending.flush(messages);
}

/// Extracts plain reasoning text from a Responses `reasoning` item.
fn extract_reasoning_text(item: &Map<String, Value>) -> Option<String> {
    let collect = |field: &str| -> Vec<&str> {
        item.get(field)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|part| {
                part.as_str()
                    .or_else(|| part.get("text").and_then(Value::as_str))
            })
            .filter(|text| !text.is_empty())
            .collect()
    };
    let mut parts = collect("content");
    if parts.is_empty() {
        parts = collect("summary");
    }
    (!parts.is_empty()).then(|| parts.join("\n"))
}

/// Converts a Responses message `content` field to Chat Completions format.
fn convert_message_content(content: Option<&Value>) -> Value {
    match content {
        None | Some(Value::Null) => Value::String(String::new()),
        Some(Value::String(text)) => Value::String(text.clone()),
        Some(Value::Array(parts)) => {
            let converted: Vec<Value> = parts.iter().filter_map(convert_content_part).collect();
            let has_non_text = converted
                .iter()
                .any(|part| part.get("type").and_then(Value::as_str) != Some("text"));
            if !has_non_text {
                let text = converted
                    .iter()
                    .filter_map(|part| part.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("\n");
                return Value::String(text);
            }
            Value::Array(converted)
        }
        Some(other) => Value::String(other.to_string()),
    }
}

/// Converts a `function_call_output.output` field, preserving images when present.
fn convert_tool_output(output: Option<&Value>) -> Value {
    match output {
        None | Some(Value::Null) => Value::String(" ".into()),
        Some(Value::String(text)) => Value::String(if text.is_empty() {
            " ".into()
        } else {
            text.clone()
        }),
        Some(Value::Array(parts)) => {
            let converted: Vec<Value> = parts.iter().filter_map(convert_content_part).collect();
            let has_image = converted
                .iter()
                .any(|part| part.get("type").and_then(Value::as_str) == Some("image_url"));
            if has_image {
                return Value::Array(converted);
            }
            let text = converted
                .iter()
                .filter_map(|part| part.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n");
            Value::String(if text.is_empty() { " ".into() } else { text })
        }
        Some(other) => Value::String(other.to_string()),
    }
}

/// Converts a single Responses content part into a Chat Completions content part.
fn convert_content_part(part: &Value) -> Option<Value> {
    if let Some(text) = part.as_str() {
        return Some(json!({"type": "text", "text": text}));
    }
    let object = part.as_object()?;
    match object.get("type").and_then(Value::as_str) {
        Some("input_text" | "output_text" | "text") => {
            let text = object.get("text").and_then(Value::as_str)?;
            Some(json!({"type": "text", "text": text}))
        }
        Some("refusal") => {
            let text = object.get("refusal").and_then(Value::as_str)?;
            Some(json!({"type": "text", "text": text}))
        }
        Some("input_image") => {
            let mut image = Map::new();
            match object.get("image_url") {
                Some(Value::String(url)) if !url.is_empty() => {
                    image.insert("url".into(), Value::String(url.clone()));
                }
                Some(Value::Object(inner)) if inner.get("url").is_some_and(Value::is_string) => {
                    image.clone_from(inner);
                }
                _ => return None,
            }
            if !image.contains_key("detail")
                && let Some(detail) = object.get("detail").and_then(Value::as_str)
            {
                image.insert("detail".into(), Value::String(detail.to_owned()));
            }
            Some(json!({"type": "image_url", "image_url": Value::Object(image)}))
        }
        Some("image_url") => {
            let image_url = object.get("image_url")?;
            match image_url {
                Value::String(url) if !url.is_empty() => {
                    Some(json!({"type": "image_url", "image_url": {"url": url}}))
                }
                Value::Object(inner) if inner.get("url").is_some_and(Value::is_string) => {
                    Some(json!({"type": "image_url", "image_url": inner}))
                }
                _ => None,
            }
        }
        Some("unknown") => None,
        _ => object
            .get("text")
            .and_then(Value::as_str)
            .map(|text| json!({"type": "text", "text": text})),
    }
}

/// Normalizes a flat Responses or nested Chat function tool definition to Chat shape.
fn convert_tool(tool: &Value) -> Option<Value> {
    let object = tool.as_object()?;
    if object.get("function").is_some_and(Value::is_object) {
        return Some(tool.clone());
    }
    let name = object.get("name")?.as_str()?;
    let mut function = Map::new();
    function.insert("name".into(), Value::String(name.to_owned()));
    for key in ["description", "parameters", "strict"] {
        if let Some(value) = object.get(key).filter(|v| !v.is_null()) {
            function.insert(key.into(), value.clone());
        }
    }
    Some(json!({"type": "function", "function": Value::Object(function)}))
}

/// Normalizes a Responses `tool_choice` to Chat Completions shape.
fn convert_tool_choice(choice: &Value) -> Value {
    if let Some(object) = choice.as_object()
        && object.get("type").and_then(Value::as_str) == Some("function")
        && !object.contains_key("function")
        && let Some(name) = object.get("name").and_then(Value::as_str)
    {
        return json!({"type": "function", "function": {"name": name}});
    }
    choice.clone()
}

/// Emits accumulated streaming tool calls in index order.
async fn flush_tools(
    tools: &mut BTreeMap<usize, StreamToolCall>,
    tx: &mpsc::Sender<Result<Event, String>>,
) -> bool {
    for (_, call) in std::mem::take(tools) {
        if tx
            .send(Ok(Event::Tool {
                id: call.id,
                name: call.name,
                arguments: if call.arguments.is_empty() {
                    "{}".to_owned()
                } else {
                    call.arguments
                },
            }))
            .await
            .is_err()
        {
            return false;
        }
    }
    true
}

/// Reads an upstream `/v1/chat/completions` SSE stream into `translation::Event`s.
async fn consume_chat_stream(response: reqwest::Response, tx: mpsc::Sender<Result<Event, String>>) {
    let mut stream = response.bytes_stream();
    let mut decoder = SseRawLineDecoder::new(
        "CoDev stream line exceeded size limit",
        "CoDev stream frame exceeded size limit",
    );
    let mut tools = BTreeMap::<usize, StreamToolCall>::new();
    let mut saw_done = false;

    while let Some(chunk) = stream.next().await {
        let Ok(bytes) = chunk else {
            let _ = tx
                .send(Err("Failed reading CoDev chat stream".into()))
                .await;
            return;
        };
        let (frames, decode_error) = match decoder.push_chunk(&bytes) {
            Ok(frames) => (frames, None),
            Err((frames, err)) => (frames, Some(err)),
        };
        for (_, data) in frames {
            if !process_sse_data(&data, &mut tools, &mut saw_done, &tx).await {
                return;
            }
        }
        if let Some(err) = decode_error {
            let _ = tx.send(Err(err.to_owned())).await;
            return;
        }
    }
    if !saw_done && flush_tools(&mut tools, &tx).await {
        let _ = tx.send(Ok(Event::Done)).await;
    }
}

/// Decodes one Chat Completions SSE `data` payload and emits events.
async fn process_sse_data(
    payload: &str,
    tools: &mut BTreeMap<usize, StreamToolCall>,
    saw_done: &mut bool,
    tx: &mpsc::Sender<Result<Event, String>>,
) -> bool {
    let payload = payload.trim();
    if payload.is_empty() {
        return true;
    }
    if payload == "[DONE]" {
        *saw_done = true;
        if !flush_tools(tools, tx).await {
            return false;
        }
        return tx.send(Ok(Event::Done)).await.is_ok();
    }
    let Ok(chunk) = serde_json::from_str::<Value>(payload) else {
        return true;
    };
    if let Some(message) = chunk
        .pointer("/error/message")
        .and_then(Value::as_str)
        .filter(|message| !message.is_empty())
    {
        let _ = tx.send(Err(message.to_owned())).await;
        return false;
    }
    if let Some(usage) = chunk.get("usage").and_then(Value::as_object) {
        let input = usage
            .get("prompt_tokens")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let output = usage
            .get("completion_tokens")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        if tx.send(Ok(Event::Usage { input, output })).await.is_err() {
            return false;
        }
    }
    let Some(choice) = chunk
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
    else {
        return true;
    };
    if let Some(delta) = choice.get("delta").and_then(Value::as_object) {
        if let Some(thinking) = delta
            .get("reasoning_content")
            .or_else(|| delta.get("reasoning"))
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            && tx
                .send(Ok(Event::Thinking(thinking.to_owned())))
                .await
                .is_err()
        {
            return false;
        }
        if let Some(content) = delta
            .get("content")
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            && tx.send(Ok(Event::Text(content.to_owned()))).await.is_err()
        {
            return false;
        }
        if let Some(deltas) = delta.get("tool_calls").and_then(Value::as_array) {
            for entry in deltas {
                let index = entry
                    .get("index")
                    .and_then(Value::as_u64)
                    .and_then(|n| usize::try_from(n).ok())
                    .unwrap_or(0);
                let slot = tools.entry(index).or_default();
                if let Some(id) = entry.get("id").and_then(Value::as_str) {
                    slot.id.push_str(id);
                }
                if let Some(function) = entry.get("function").and_then(Value::as_object) {
                    if let Some(name) = function.get("name").and_then(Value::as_str) {
                        slot.name.push_str(name);
                    }
                    if let Some(args) = function.get("arguments").and_then(Value::as_str) {
                        slot.arguments.push_str(args);
                    }
                }
            }
        }
    }
    !choice.get("finish_reason").is_some_and(Value::is_string) || flush_tools(tools, tx).await
}

/// Reads an upstream non-streaming `/v1/chat/completions` JSON response into `translation::Event`s.
async fn consume_chat_json(response: reqwest::Response, tx: mpsc::Sender<Result<Event, String>>) {
    let Ok(body) = response.bytes().await else {
        let _ = tx
            .send(Err("Failed reading CoDev chat response".into()))
            .await;
        return;
    };
    let Ok(value) = serde_json::from_slice::<Value>(&body) else {
        let _ = tx
            .send(Err("Invalid CoDev chat JSON response".into()))
            .await;
        return;
    };
    if let Some(message) = value
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("message"))
        .and_then(Value::as_object)
    {
        if let Some(thinking) = message
            .get("reasoning_content")
            .or_else(|| message.get("reasoning"))
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            && tx
                .send(Ok(Event::Thinking(thinking.to_owned())))
                .await
                .is_err()
        {
            return;
        }
        if let Some(content) = message
            .get("content")
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            && tx.send(Ok(Event::Text(content.to_owned()))).await.is_err()
        {
            return;
        }
        if let Some(tool_calls) = message.get("tool_calls").and_then(Value::as_array) {
            for call in tool_calls {
                let id = call
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let name = call
                    .pointer("/function/name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let arguments = call
                    .pointer("/function/arguments")
                    .and_then(Value::as_str)
                    .unwrap_or("{}")
                    .to_owned();
                if tx
                    .send(Ok(Event::Tool {
                        id,
                        name,
                        arguments,
                    }))
                    .await
                    .is_err()
                {
                    return;
                }
            }
        }
    }
    if let Some(usage) = value.get("usage").and_then(Value::as_object) {
        let input = usage
            .get("prompt_tokens")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let output = usage
            .get("completion_tokens")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let _ = tx.send(Ok(Event::Usage { input, output })).await;
    }
    let _ = tx.send(Ok(Event::Done)).await;
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    /// Only Responses payloads containing image parts trigger the chat fallback.
    #[test]
    fn detects_image_parts_in_messages_and_tool_outputs() {
        let text_only = json!({
            "model": "zai-org/GLM-5.3-Flash",
            "input": [{"role": "user", "content": [{"type": "input_text", "text": "hello"}]}]
        });
        assert!(!needs_chat_fallback(text_only.to_string().as_bytes()));

        let user_image = json!({
            "model": "zai-org/GLM-5.3-Flash",
            "input": [{
                "role": "user",
                "content": [
                    {"type": "input_text", "text": "look"},
                    {"type": "input_image", "image_url": "data:image/png;base64,AAA"}
                ]
            }]
        });
        assert!(needs_chat_fallback(user_image.to_string().as_bytes()));

        let tool_image = json!({
            "model": "zai-org/GLM-5.3-Flash",
            "input": [{
                "type": "function_call_output",
                "call_id": "call_1",
                "output": [
                    {"type": "input_text", "text": "screenshot"},
                    {"type": "input_image", "image_url": "data:image/png;base64,AAA"}
                ]
            }]
        });
        assert!(needs_chat_fallback(tool_image.to_string().as_bytes()));
    }

    /// Converts multimodal history, reasoning, tools, and image tool outputs into chat shape.
    #[test]
    fn converts_multimodal_responses_request_to_chat_completions() {
        let req = json!({
            "model": "zai-org/GLM-5.3-Flash",
            "instructions": "Be brief.",
            "stream": true,
            "max_output_tokens": 512,
            "reasoning": {"effort": "high", "summary": "auto"},
            "tools": [{
                "type": "function",
                "name": "bash",
                "description": "Run a shell command",
                "parameters": {"type": "object", "properties": {}}
            }],
            "tool_choice": {"type": "function", "name": "bash"},
            "input": [
                {
                    "role": "user",
                    "content": [
                        {"type": "input_text", "text": "check this"},
                        {"type": "input_image", "image_url": "data:image/png;base64,AAA", "detail": "high"},
                        {"type": "unknown"}
                    ]
                },
                {
                    "type": "reasoning",
                    "summary": [],
                    "content": [{"type": "reasoning_text", "text": "Inspect the image."}]
                },
                {
                    "type": "function_call",
                    "call_id": "call_1",
                    "name": "bash",
                    "arguments": "{\"cmd\":\"ls\"}"
                },
                {
                    "type": "function_call_output",
                    "call_id": "call_1",
                    "output": [
                        {"type": "input_text", "text": "done"},
                        {"type": "input_image", "image_url": "data:image/png;base64,BBB"}
                    ]
                }
            ]
        });

        let converted = build_chat_request(req.to_string().as_bytes()).unwrap();
        assert_eq!(converted.model, "zai-org/GLM-5.3-Flash");
        assert!(converted.stream);
        let chat: Value = serde_json::from_slice(&converted.body).unwrap();
        assert_eq!(chat["max_tokens"], 512);
        assert_eq!(chat["reasoning_effort"], "high");
        assert_eq!(chat["stream_options"]["include_usage"], true);
        assert_eq!(chat["tools"][0]["function"]["name"], "bash");
        assert_eq!(chat["tool_choice"]["function"]["name"], "bash");
        assert_eq!(chat["messages"].as_array().unwrap().len(), 4);
        assert_eq!(
            chat["messages"][0],
            json!({"role": "system", "content": "Be brief."})
        );
        assert_eq!(
            chat["messages"][1],
            json!({
                "role": "user",
                "content": [
                    {"type": "text", "text": "check this"},
                    {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAA", "detail": "high"}}
                ]
            })
        );
        assert_eq!(
            chat["messages"][2],
            json!({
                "role": "assistant",
                "content": null,
                "reasoning_content": "Inspect the image.",
                "tool_calls": [{
                    "id": "call_1",
                    "type": "function",
                    "function": {"name": "bash", "arguments": "{\"cmd\":\"ls\"}"}
                }]
            })
        );
        assert_eq!(
            chat["messages"][3],
            json!({
                "role": "tool",
                "tool_call_id": "call_1",
                "content": [
                    {"type": "text", "text": "done"},
                    {"type": "image_url", "image_url": {"url": "data:image/png;base64,BBB"}}
                ]
            })
        );
    }

    /// Translates streaming chat SSE chunks with thinking, text, tools, and usage into Responses SSE.
    #[tokio::test]
    async fn translates_chat_sse_stream_to_responses_events() {
        let (tx, rx) = mpsc::channel(16);
        let mut tools = BTreeMap::new();
        let mut done = false;
        let payloads = [
            r#"{"choices":[{"delta":{"reasoning_content":"Thinking..."}}]}"#,
            r#"{"choices":[{"delta":{"content":"Answer"}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"bash","arguments":"{\"a\":"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"1}"}}]}}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
            r#"{"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":5}}"#,
            "[DONE]",
        ];
        for payload in payloads {
            assert!(process_sse_data(payload, &mut tools, &mut done, &tx).await);
        }
        assert!(done);
        drop(tx);

        let response =
            translation::respond(rx, "zai-org/GLM-5.3-Flash".into(), true, true, false, None).await;
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let text = String::from_utf8(body.to_vec()).unwrap();
        assert!(text.contains("response.reasoning_text.delta"));
        assert!(text.contains("Thinking..."));
        assert!(text.contains("response.output_text.delta"));
        assert!(text.contains("Answer"));
        assert!(text.contains("response.function_call_arguments.done"));
        assert!(text.contains(r#"\"a\":1"#));
        assert!(text.contains(r#""input_tokens":12"#));
        assert!(text.contains(r#""output_tokens":5"#));
        assert!(text.contains("data: [DONE]"));
    }
}
