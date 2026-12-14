use super::{SettingsStore, internal_error, unix_now};
use crate::database::transaction_with_retry;
use crate::storage::VirtualKey;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

/// Resets a non-revoked virtual key's token usage counter and restarts its window.
#[utoipa::path(post, path = "/api/keys/{id}/reset-usage", operation_id = "resetKeyUsage",
    params(("id" = String, Path, description = "Virtual key ID")),
    responses((status = 204, description = "Key token usage reset"),
        (status = 404, description = "Key not found"),
        (status = 409, description = "Key is revoked"),
        (status = 500, description = "Settings store error")))]
pub(in crate::server) async fn reset_key_usage(
    State(store): State<SettingsStore>,
    Path(id): Path<String>,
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
        let window_start = row.token_limit_window_secs.map(|_| unix_now());
        let mut update = row.update();
        update.set_tokens_used(0);
        update.set_tokens_window_start(window_start);
        update.exec(&mut tx).await?;
        tx.commit().await?;
        Ok(StatusCode::NO_CONTENT)
    });
    match result {
        Ok(status) => status.into_response(),
        Err(err) => internal_error(&err.to_string()),
    }
}
