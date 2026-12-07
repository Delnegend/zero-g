use axum::body::Bytes;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// `CoDev`'s Responses backend requires an item ID on replayed function calls,
/// even though `OpenAI` allows clients to omit it.
pub(super) fn normalize(body: Bytes) -> Bytes {
    let Ok(mut request) = serde_json::from_slice::<Value>(&body) else {
        return body;
    };
    let Some(items) = request.get_mut("input").and_then(Value::as_array_mut) else {
        return body;
    };

    let mut changed = false;
    for item in items.iter_mut().filter_map(Value::as_object_mut) {
        if item.get("type").and_then(Value::as_str) != Some("function_call")
            || !item.get("id").is_none_or(Value::is_null)
        {
            continue;
        }
        let Some(call_id) = item
            .get("call_id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        else {
            continue;
        };
        // Derive a stable item ID without changing the call_id that links the tool output.
        let encoded = URL_SAFE_NO_PAD.encode(Sha256::digest(call_id.as_bytes()));
        item.insert("id".into(), Value::String(format!("fc_{encoded}")));
        changed = true;
    }

    if changed && let Ok(encoded) = serde_json::to_vec(&request) {
        return Bytes::from(encoded);
    }
    body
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

    /// Requests without a usable call to repair retain their original bytes.
    #[test]
    fn leaves_other_payloads_untouched() {
        for input in [
            "not JSON",
            r#"{ "input": "hello" }"#,
            r#"{ "input": [{"type": "function_call", "id": "fc_original", "call_id": "call_1"}] }"#,
            r#"{ "input": [{"type": "function_call", "call_id": ""}] }"#,
            r#"{ "input": [{"type": "function_call", "call_id": 123}] }"#,
        ] {
            let body = Bytes::from_static(input.as_bytes());
            assert_eq!(normalize(body.clone()), body);
        }
    }
}
