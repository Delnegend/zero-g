use super::{SettingsStore, internal_error};
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Json, Response};

/// Virtual key from `Authorization: Bearer`, or from `x-api-key` as Anthropic clients send it.
pub(crate) fn virtual_key(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.split_once(' '))
        .filter(|(scheme, token)| scheme.eq_ignore_ascii_case("bearer") && !token.trim().is_empty())
        .map(|(_, token)| token.trim())
        .or_else(|| {
            headers
                .get("x-api-key")
                .and_then(|h| h.to_str().ok())
                .map(str::trim)
                .filter(|token| !token.is_empty())
        })
}

/// Authenticates a virtual key and attaches provider and permission context.
///
/// Unified inference dispatch has already authenticated the token and loaded the
/// provider; request extensions are only ever set by server code, so that context
/// is reused when present. The token, provider kind, and provider permission are
/// still checked here.
pub(crate) async fn virtual_key_auth(
    State((store, kind)): State<(SettingsStore, &'static str)>,
    Path(id): Path<String>,
    mut req: Request,
    next: Next,
) -> Response {
    if req.method() == Method::OPTIONS {
        return next.run(req).await;
    }
    let provider = match req
        .extensions()
        .get::<crate::provider::registry::Provider>()
        .filter(|provider| provider.id == id)
        .cloned()
    {
        Some(provider) => Ok(Some(provider)),
        None => crate::provider::registry::get(&store.database, &id).await,
    };
    let provider = match provider {
        Ok(Some(provider)) if provider.kind == kind => provider,
        Ok(_) => {
            return (
                StatusCode::NOT_FOUND,
                Json(super::super::error_body(
                    "Provider not found",
                    "invalid_request_error",
                    Some("provider_not_found"),
                )),
            )
                .into_response();
        }
        Err(err) => return internal_error(&err),
    };
    let Some(token) = virtual_key(req.headers()) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(super::super::error_body(
                "A virtual key is required",
                "authentication_error",
                None,
            )),
        )
            .into_response();
    };
    let permissions = match req.extensions().get::<super::Permissions>().cloned() {
        Some(permissions) => Ok(Some(permissions)),
        None => store.permissions(token, req.extensions().get()).await,
    };
    match permissions {
        Ok(Some(permissions))
            if permissions.providers.is_empty()
                || permissions.providers.iter().any(|p| p == &id) =>
        {
            if req.method() == Method::POST && permissions.token_limit_exceeded {
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(super::super::error_body(
                        "Virtual key token limit exceeded",
                        "rate_limit_error",
                        Some("token_limit_exceeded"),
                    )),
                )
                    .into_response();
            }
            let session =
                crate::provider::common::session::RequestSession::new(req.headers(), token, &id);
            req.extensions_mut().insert(session);
            req.extensions_mut().insert(provider);
            req.extensions_mut().insert(permissions);
            next.run(req).await
        }
        Ok(Some(_)) => (
            StatusCode::FORBIDDEN,
            Json(super::super::error_body(
                "Virtual key does not permit this provider",
                "permission_error",
                None,
            )),
        )
            .into_response(),
        Ok(None) => (
            StatusCode::UNAUTHORIZED,
            Json(super::super::error_body(
                "Invalid virtual key",
                "authentication_error",
                None,
            )),
        )
            .into_response(),
        Err(err) => internal_error(&err),
    }
}
