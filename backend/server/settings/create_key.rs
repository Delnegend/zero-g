use super::{CreateKey, CreatedKey, SettingsStore, internal_error, providers_exist};
use crate::database::transaction_with_retry;
use crate::storage::VirtualKey;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use base64::Engine as _;
use ring::{
    digest,
    rand::{SecureRandom, SystemRandom},
};

/// Validates static fields of a key creation request before opening a transaction.
fn validate_create_key(input: &CreateKey, now: i64) -> Result<(), &'static str> {
    if input.name.trim().is_empty() || input.models.iter().any(|m| m.trim().is_empty()) {
        return Err("Invalid key name, provider, or model");
    }
    if input.expires_at.is_some_and(|expires| expires <= now) {
        return Err("Expiration must be in the future");
    }
    if input.token_limit.is_some_and(|limit| limit <= 0) {
        return Err("Token limit must be greater than zero");
    }
    if input.token_limit.is_none() && input.token_limit_window.is_some() {
        return Err("A token limit window requires a token limit");
    }
    Ok(())
}

/// Creates a virtual key and returns its token once.
#[utoipa::path(post, path = "/api/keys", operation_id = "createKey",
    request_body = CreateKey,
    responses((status = 201, body = CreatedKey),
        (status = 400, description = "Invalid key", body = String, content_type = "text/plain"),
        (status = 500, description = "Settings store error")))]
pub(in crate::server) async fn create_key(
    State(store): State<SettingsStore>,
    Json(input): Json<CreateKey>,
) -> Response {
    let created_at = super::unix_now();
    if let Err(message) = validate_create_key(&input, created_at) {
        return (StatusCode::BAD_REQUEST, message).into_response();
    }
    let mut random = [0u8; 32];
    if SystemRandom::new().fill(&mut random).is_err() {
        return internal_error("Secure randomness unavailable");
    }
    let token = format!(
        "zg-{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(random)
    );
    let hash = digest::digest(&digest::SHA256, token.as_bytes());
    let id = uuid::Uuid::new_v4().to_string();
    let token_limit_window_secs = input
        .token_limit_window
        .map(super::TokenLimitWindow::seconds);
    let tokens_window_start = token_limit_window_secs.map(|_| created_at);
    let tokens_reset_at = token_limit_window_secs.map(|window| created_at.saturating_add(window));
    let providers = match serde_json::to_string(&input.providers) {
        Ok(v) => v,
        Err(e) => return internal_error(&e.to_string()),
    };
    let models = match serde_json::to_string(&input.models) {
        Ok(v) => v,
        Err(e) => return internal_error(&e.to_string()),
    };
    let result = transaction_with_retry!(store.database, |mut tx| {
        if input
            .expires_at
            .is_some_and(|expires| expires <= super::unix_now())
        {
            return Ok(Some("Expiration must be in the future"));
        }
        if !providers_exist(&mut tx, &input.providers).await? {
            return Ok(Some("Invalid key provider"));
        }
        toasty::create!(VirtualKey {
            id: id.clone(),
            name: input.name.clone(),
            key_hash: hash.as_ref().to_vec(),
            providers: providers.clone(),
            models: models.clone(),
            created_at,
            expires_at: input.expires_at,
            revoked_at: None,
            token_limit: input.token_limit,
            token_limit_window_secs,
            tokens_used: 0,
            tokens_window_start
        })
        .exec(&mut tx)
        .await?;
        tx.commit().await?;
        Ok(None)
    });
    match result {
        Ok(None) => (
            StatusCode::CREATED,
            Json(CreatedKey {
                id,
                name: input.name,
                providers: input.providers,
                models: input.models,
                created_at,
                expires_at: input.expires_at,
                revoked_at: None,
                token_limit: input.token_limit,
                token_limit_window: input.token_limit_window,
                tokens_used: 0,
                tokens_reset_at,
                key: token,
            }),
        )
            .into_response(),
        Ok(Some(message)) => (StatusCode::BAD_REQUEST, message).into_response(),
        Err(err) => internal_error(&err.to_string()),
    }
}
