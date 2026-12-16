use axum::body::Body;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Json, Response};
use serde_json::Value;

use super::{error, filter_models};
use crate::openai::{Model, ModelListResponse};
use crate::server::settings::Permissions;

/// Builds an OpenAI-compatible JSON error response for dynamic error messages.
pub(crate) fn error_response(
    status: StatusCode,
    message: &str,
    kind: &str,
    code: &str,
) -> Response {
    (
        status,
        Json(crate::server::error_body(message, kind, Some(code))),
    )
        .into_response()
}

/// Filters a discovered model list and formats either an `OpenAI` model list or a 502 error.
pub(crate) fn model_list_response(
    result: Result<Vec<Model>, String>,
    allow: impl Fn(&Model) -> bool,
) -> Response {
    match result {
        Ok(mut data) => {
            data.retain(allow);
            Json(ModelListResponse {
                object: "list".into(),
                data,
            })
            .into_response()
        }
        Err(message) => error_response(
            StatusCode::BAD_GATEWAY,
            &message,
            "upstream_error",
            "bad_gateway",
        ),
    }
}

/// Forward unrestricted model responses unchanged, filtering successful restricted lists.
pub(crate) async fn model_response(
    response: reqwest::Response,
    permissions: &Permissions,
) -> Response {
    if !response.status().is_success() || permissions.models.is_empty() {
        return crate::provider::openai::forward(response);
    }
    let status = response.status();
    let content_type = response.headers().get(header::CONTENT_TYPE).cloned();
    let Ok(mut value) = response.json::<Value>().await else {
        return invalid_model_list();
    };
    if !filter_models(&mut value, permissions) {
        return invalid_model_list();
    }
    let mut result = Response::new(Body::from(value.to_string()));
    *result.status_mut() = status;
    if let Some(value) = content_type {
        result.headers_mut().insert(header::CONTENT_TYPE, value);
    }
    result
}

/// Reports an upstream model response that cannot be filtered.
fn invalid_model_list() -> Response {
    error(
        StatusCode::BAD_GATEWAY,
        "Invalid upstream model list",
        "upstream_error",
        "bad_gateway",
    )
    .into_response()
}
