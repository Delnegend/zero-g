use super::{
    SettingsStore, TokenLimitWindow, UpdateKey, internal_error, providers_exist, token_limit,
    unix_now,
};
use crate::database::transaction_with_retry;
use crate::storage::VirtualKey;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};

/// Changes configuration, expiration, or token limit of a non-revoked key.
#[utoipa::path(patch, path = "/api/keys/{id}", operation_id = "updateKey",
    params(("id" = String, Path, description = "Virtual key ID")),
    request_body = UpdateKey,
    responses((status = 204, description = "Key updated"),
        (status = 400, description = "Invalid key configuration or past expiration"),
        (status = 404, description = "Key not found"),
        (status = 409, description = "Key is revoked"),
        (status = 500, description = "Settings store error")))]
#[allow(clippy::too_many_lines)]
pub(in crate::server) async fn update_key(
    State(store): State<SettingsStore>,
    Path(id): Path<String>,
    Json(input): Json<UpdateKey>,
) -> Response {
    let result = transaction_with_retry!(store.database, |mut tx| {
        let Some(mut row) = VirtualKey::filter_by_id(id.as_str())
            .first()
            .exec(&mut tx)
            .await?
        else {
            return Ok(StatusCode::NOT_FOUND);
        };
        if row.revoked_at.is_some() {
            return Ok(StatusCode::CONFLICT);
        }
        let now = unix_now();
        let name = input.name.as_deref().map(str::trim);
        if name.is_some_and(str::is_empty)
            || input
                .expires_at
                .flatten()
                .is_some_and(|expires| expires <= now)
        {
            return Ok(StatusCode::BAD_REQUEST);
        }
        if let Some(providers) = &input.providers
            && !providers_exist(&mut tx, providers).await?
        {
            return Ok(StatusCode::BAD_REQUEST);
        }
        if input
            .models
            .as_ref()
            .is_some_and(|models| models.iter().any(|m| m.trim().is_empty()))
        {
            return Ok(StatusCode::BAD_REQUEST);
        }
        let next_limit = input.token_limit.unwrap_or(row.token_limit);
        if next_limit.is_some_and(|limit| limit <= 0) {
            return Ok(StatusCode::BAD_REQUEST);
        }
        if next_limit.is_none() && input.token_limit_window.flatten().is_some() {
            return Ok(StatusCode::BAD_REQUEST);
        }
        let (Ok(providers), Ok(models)) = (
            input
                .providers
                .as_ref()
                .map(serde_json::to_string)
                .transpose(),
            input.models.as_ref().map(serde_json::to_string).transpose(),
        ) else {
            return Ok(StatusCode::BAD_REQUEST);
        };
        let token_limit_changed = input.token_limit.is_some() || input.token_limit_window.is_some();
        // Only supplied fields are written; Toasty rejects an update with no
        // assignments, so an empty patch writes nothing.
        if name.is_none()
            && input.expires_at.is_none()
            && providers.is_none()
            && models.is_none()
            && !token_limit_changed
        {
            return Ok(StatusCode::NO_CONTENT);
        }
        let (next_window_secs, next_used, next_window_start) = if next_limit.is_none() {
            (None, 0, None)
        } else {
            let next_window = match input.token_limit_window {
                Some(window) => window.map(TokenLimitWindow::seconds),
                None => row.token_limit_window_secs,
            };
            if row.token_limit.is_none() {
                (next_window, 0, next_window.map(|_| now))
            } else {
                let current = token_limit::window_state(
                    row.tokens_used,
                    row.tokens_window_start,
                    row.token_limit_window_secs,
                    now,
                );
                let window_start = if next_window == row.token_limit_window_secs {
                    current.window_start
                } else {
                    next_window.map(|_| now)
                };
                (next_window, current.tokens_used, window_start)
            }
        };
        let mut update = row.update();
        if let Some(name) = name {
            update.set_name(name.to_owned());
        }
        if let Some(expires_at) = input.expires_at {
            update.set_expires_at(expires_at);
        }
        if let Some(providers) = providers {
            update.set_providers(providers);
        }
        if let Some(models) = models {
            update.set_models(models);
        }
        if token_limit_changed {
            update.set_token_limit(next_limit);
            update.set_token_limit_window_secs(next_window_secs);
            update.set_tokens_used(next_used);
            update.set_tokens_window_start(next_window_start);
        }
        update.exec(&mut tx).await?;
        tx.commit().await?;
        Ok(StatusCode::NO_CONTENT)
    });
    match result {
        Ok(status) => status.into_response(),
        Err(err) => internal_error(&err.to_string()),
    }
}
