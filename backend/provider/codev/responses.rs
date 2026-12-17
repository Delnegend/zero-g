use axum::body::Bytes;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

/// Normalizes `OpenAI` Responses request bodies for `CoDev`'s gateway.
///
/// `CoDev`'s Responses backend enforces stricter item shapes than `OpenAI`:
/// - `function_call` and `reasoning` items must carry a non-null string `id`.
/// - `reasoning` items must carry `summary: []` and `reasoning_text` content parts.
/// - `function_call_output.output` must be a non-empty string.
/// - message content parts use `input_text` / `output_text` rather than `text`.
pub(super) fn normalize(body: Bytes) -> Bytes {
    let Ok(mut request) = serde_json::from_slice::<Value>(&body) else {
        return body;
    };
    let Some(items) = request.get_mut("input").and_then(Value::as_array_mut) else {
        return body;
    };

    let mut changed = false;
    for (index, item) in items.iter_mut().enumerate() {
        let Some(object) = item.as_object_mut() else {
            continue;
        };
        let item_changed = match object.get("type").and_then(Value::as_str) {
            Some("function_call") => normalize_function_call(object),
            Some("reasoning") => normalize_reasoning(index, object),
            Some("function_call_output") => normalize_function_call_output(object),
            Some("message") | None => normalize_message(object),
            Some(_) => false,
        };
        changed |= item_changed;
    }

    if changed && let Ok(encoded) = serde_json::to_vec(&request) {
        return Bytes::from(encoded);
    }
    body
}

/// Derives a stable, prefixed item ID from a SHA-256 digest.
fn stable_id(prefix: &str, seed: &[u8]) -> String {
    let encoded = URL_SAFE_NO_PAD.encode(Sha256::digest(seed));
    format!("{prefix}_{encoded}")
}

/// Fills in a missing or null `id` on a replayed `function_call` item.
fn normalize_function_call(item: &mut Map<String, Value>) -> bool {
    if !item.get("id").is_none_or(Value::is_null) {
        return false;
    }
    let Some(call_id) = item
        .get("call_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
    else {
        return false;
    };
    // Derive a stable item ID without changing the call_id that links the tool output.
    item.insert(
        "id".into(),
        Value::String(stable_id("fc", call_id.as_bytes())),
    );
    true
}

/// Repairs a replayed `reasoning` item so both the router and vLLM accept it.
fn normalize_reasoning(index: usize, item: &mut Map<String, Value>) -> bool {
    let mut changed = false;

    if let Some(parts) = item.get_mut("content").and_then(Value::as_array_mut) {
        for part in parts.iter_mut().filter_map(Value::as_object_mut) {
            let needs_type = part.get("text").is_some_and(Value::is_string)
                && matches!(
                    part.get("type").and_then(Value::as_str),
                    None | Some("text")
                );
            if needs_type {
                part.insert("type".into(), Value::String("reasoning_text".into()));
                changed = true;
            }
        }
    }

    // CoDev's Rust router rejects object entries in `summary` while Python vLLM
    // rejects string entries, so only an empty `summary` array passes both.
    let summary_is_empty = item
        .get("summary")
        .and_then(Value::as_array)
        .is_some_and(Vec::is_empty);
    if !summary_is_empty {
        let content_is_empty = item
            .get("content")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty);
        if content_is_empty {
            let rescued: Vec<Value> = item
                .get("summary")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(extract_text)
                .filter(|text| !text.is_empty())
                .map(|text| {
                    let mut part = Map::new();
                    part.insert("type".into(), Value::String("reasoning_text".into()));
                    part.insert("text".into(), Value::String(text.to_owned()));
                    Value::Object(part)
                })
                .collect();
            if !rescued.is_empty() {
                item.insert("content".into(), Value::Array(rescued));
            }
        }
        item.insert("summary".into(), Value::Array(Vec::new()));
        changed = true;
    }

    if item.get("id").is_none_or(Value::is_null) {
        let mut hasher = Sha256::new();
        hasher.update(index.to_le_bytes());
        hasher.update(b":");
        if let Ok(encoded) = serde_json::to_vec(item) {
            hasher.update(encoded);
        }
        let encoded = URL_SAFE_NO_PAD.encode(hasher.finalize());
        item.insert("id".into(), Value::String(format!("rs_{encoded}")));
        changed = true;
    }

    changed
}

/// Extracts plain text from a string or a content-part object with a string `text` field.
fn extract_text(value: &Value) -> Option<&str> {
    value
        .as_str()
        .or_else(|| value.get("text").and_then(Value::as_str))
}

/// Coerces `function_call_output.output` to a non-empty string.
fn normalize_function_call_output(item: &mut Map<String, Value>) -> bool {
    let Some(output) = item.get("output") else {
        item.insert("output".into(), Value::String(" ".into()));
        return true;
    };
    if let Some(text) = output.as_str() {
        if !text.is_empty() {
            return false;
        }
        item.insert("output".into(), Value::String(" ".into()));
        return true;
    }

    let flattened = match output {
        Value::Null => String::new(),
        Value::Array(parts) => flatten_output_parts(parts),
        other => other.to_string(),
    };
    let replacement = if flattened.is_empty() {
        " ".to_owned()
    } else {
        flattened
    };
    item.insert("output".into(), Value::String(replacement));
    true
}

/// Flattens a Responses `function_call_output` content array into plain text.
fn flatten_output_parts(parts: &[Value]) -> String {
    let mut lines = Vec::with_capacity(parts.len());
    for part in parts {
        if let Some(text) = extract_text(part) {
            lines.push(text.to_owned());
        } else if matches!(
            part.get("type").and_then(Value::as_str),
            Some("input_image" | "image_url")
        ) {
            lines.push("[image omitted]".to_owned());
        } else {
            lines.push(part.to_string());
        }
    }
    lines.join("\n")
}

/// Rewrites chat-style `text` and `refusal` parts and removes `unknown` placeholders.
fn normalize_message(item: &mut Map<String, Value>) -> bool {
    let Some(role) = item.get("role").and_then(Value::as_str) else {
        return false;
    };
    let target_type = if role == "assistant" {
        "output_text"
    } else {
        "input_text"
    };
    let Some(parts) = item.get_mut("content").and_then(Value::as_array_mut) else {
        return false;
    };

    let mut changed = false;
    let before_len = parts.len();
    parts.retain(|part| part.get("type").and_then(Value::as_str) != Some("unknown"));
    if parts.len() != before_len {
        changed = true;
    }

    for part in parts.iter_mut().filter_map(Value::as_object_mut) {
        match part.get("type").and_then(Value::as_str) {
            Some("text") if part.get("text").is_some_and(Value::is_string) => {
                part.insert("type".into(), Value::String(target_type.into()));
                changed = true;
            }
            Some("refusal") => {
                let text = part
                    .remove("refusal")
                    .and_then(|value| value.as_str().map(str::to_owned))
                    .unwrap_or_default();
                part.insert("type".into(), Value::String(target_type.into()));
                part.insert("text".into(), Value::String(text));
                changed = true;
            }
            _ => {}
        }
    }

    if changed && parts.is_empty() {
        let mut fallback = Map::new();
        fallback.insert("type".into(), Value::String(target_type.into()));
        fallback.insert("text".into(), Value::String(" ".into()));
        parts.push(Value::Object(fallback));
    }
    changed
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Replaying consecutive tool calls only fills in missing function-call item IDs.
    #[test]
    fn fills_missing_item_ids_without_changing_tool_history() {
        let original = json!({
            "model": "zai-org/GLM-5.3-Flash",
            "stream": true,
            "input": [
                {"role": "user", "content": "Check three things."},
                {"type": "function_call", "call_id": "call_1", "name": "ping", "arguments": "{}"},
                {"type": "function_call_output", "call_id": "call_1", "output": "one"},
                {"type": "function_call", "call_id": "call_2", "name": "ping", "arguments": "{}", "id": null},
                {"type": "function_call_output", "call_id": "call_2", "output": "two"},
                {"type": "function_call", "call_id": "call_3", "name": "ping", "arguments": "{}", "id": "fc_original"},
                {"type": "function_call_output", "call_id": "call_3", "output": "three"}
            ]
        });
        let body = Bytes::from(original.to_string());
        let normalized = normalize(body.clone());
        assert_eq!(normalize(body), normalized);
        assert_eq!(normalize(normalized.clone()), normalized);

        let request: Value = serde_json::from_slice(&normalized).unwrap();
        let first_id = request["input"][1]["id"].as_str().unwrap();
        let second_id = request["input"][3]["id"].as_str().unwrap();
        assert!(first_id.starts_with("fc_") && second_id.starts_with("fc_"));
        assert_ne!(first_id, second_id);
        let mut expected = original;
        expected["input"][1]["id"] = json!(first_id);
        expected["input"][3]["id"] = json!(second_id);
        assert_eq!(request, expected);
    }

    /// Replayed reasoning items receive stable IDs, empty summaries, and `reasoning_text` parts.
    #[test]
    fn repairs_reasoning_items_deterministically() {
        let original = json!({
            "model": "zai-org/GLM-5.3-Flash",
            "stream": true,
            "input": [
                {"role": "user", "content": [{"type": "input_text", "text": "Count files."}]},
                {"type": "reasoning", "summary": [], "content": [{"type": "reasoning_text", "text": "Plan step 1."}]},
                {"type": "function_call", "call_id": "call_1", "name": "bash", "arguments": "{}"},
                {"type": "function_call_output", "call_id": "call_1", "output": "156\n"},
                {"type": "reasoning", "id": null, "content": [{"type": "text", "text": "Plan step 2."}]},
                {"type": "reasoning", "id": "rs_keep", "summary": [{"type": "summary_text", "text": "Summary thought"}]}
            ]
        });
        let body = Bytes::from(original.to_string());
        let normalized = normalize(body.clone());
        assert_eq!(normalize(body), normalized);
        assert_eq!(normalize(normalized.clone()), normalized);

        let request: Value = serde_json::from_slice(&normalized).unwrap();
        let first_id = request["input"][1]["id"].as_str().unwrap();
        let second_id = request["input"][4]["id"].as_str().unwrap();
        assert!(first_id.starts_with("rs_") && second_id.starts_with("rs_"));
        assert_ne!(first_id, second_id);
        assert_eq!(request["input"][1]["summary"], json!([]));
        assert_eq!(request["input"][4]["summary"], json!([]));
        assert_eq!(
            request["input"][4]["content"],
            json!([{"type": "reasoning_text", "text": "Plan step 2."}])
        );
        assert_eq!(request["input"][5]["id"], "rs_keep");
        assert_eq!(request["input"][5]["summary"], json!([]));
        assert_eq!(
            request["input"][5]["content"],
            json!([{"type": "reasoning_text", "text": "Summary thought"}])
        );
    }

    /// Non-string and empty function call outputs become non-empty strings.
    #[test]
    fn coerces_function_call_outputs_to_non_empty_strings() {
        let original = json!({
            "model": "zai-org/GLM-5.3-Flash",
            "input": [
                {"type": "function_call_output", "call_id": "c1", "output": [{"type": "input_text", "text": "line 1"}, {"type": "input_text", "text": "line 2"}]},
                {"type": "function_call_output", "call_id": "c2", "output": [{"type": "input_text", "text": "caption"}, {"type": "input_image", "image_url": "data:image/png;base64,AAA"}]},
                {"type": "function_call_output", "call_id": "c3", "output": ""},
                {"type": "function_call_output", "call_id": "c4", "output": null},
                {"type": "function_call_output", "call_id": "c5", "output": {"ok": true}}
            ]
        });
        let normalized = normalize(Bytes::from(original.to_string()));
        assert_eq!(normalize(normalized.clone()), normalized);
        let request: Value = serde_json::from_slice(&normalized).unwrap();
        assert_eq!(request["input"][0]["output"], "line 1\nline 2");
        assert_eq!(request["input"][1]["output"], "caption\n[image omitted]");
        assert_eq!(request["input"][2]["output"], " ");
        assert_eq!(request["input"][3]["output"], " ");
        assert_eq!(request["input"][4]["output"], "{\"ok\":true}");
    }

    /// Chat-style `text`, `refusal`, and `unknown` message parts are normalized for `CoDev`.
    #[test]
    fn rewrites_chat_text_parts_in_messages() {
        let original = json!({
            "model": "zai-org/GLM-5.3-Flash",
            "input": [
                {"role": "user", "content": [{"type": "text", "text": "hi"}, {"type": "unknown"}]},
                {"type": "message", "role": "assistant", "content": [{"type": "text", "text": "hello"}, {"type": "refusal", "refusal": "cannot do that"}]},
                {"role": "user", "content": [{"type": "unknown"}]}
            ]
        });
        let normalized = normalize(Bytes::from(original.to_string()));
        assert_eq!(normalize(normalized.clone()), normalized);
        let request: Value = serde_json::from_slice(&normalized).unwrap();
        assert_eq!(
            request["input"][0]["content"],
            json!([{"type": "input_text", "text": "hi"}])
        );
        assert_eq!(
            request["input"][1]["content"],
            json!([
                {"type": "output_text", "text": "hello"},
                {"type": "output_text", "text": "cannot do that"}
            ])
        );
        assert_eq!(
            request["input"][2]["content"],
            json!([{"type": "input_text", "text": " "}])
        );
    }

    /// Already-valid payloads and unusable items retain their original bytes.
    #[test]
    fn leaves_other_payloads_untouched() {
        for input in [
            "not JSON",
            r#"{ "input": "hello" }"#,
            r#"{ "input": [{"type": "function_call", "id": "fc_original", "call_id": "call_1"}] }"#,
            r#"{ "input": [{"type": "function_call", "call_id": ""}] }"#,
            r#"{ "input": [{"type": "function_call", "call_id": 123}] }"#,
            r#"{ "input": [{"type": "reasoning", "id": "rs_original", "summary": [], "content": [{"type": "reasoning_text", "text": "ok"}]}] }"#,
            r#"{ "input": [{"type": "function_call_output", "call_id": "call_1", "output": "ok"}] }"#,
            r#"{ "input": [{"role": "user", "content": [{"type": "input_text", "text": "hi"}]}] }"#,
        ] {
            let body = Bytes::from_static(input.as_bytes());
            assert_eq!(normalize(body.clone()), body, "{input}");
        }
    }
}
