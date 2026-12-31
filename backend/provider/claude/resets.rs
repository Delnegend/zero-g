//! Claude limit resets.
//!
//! Anthropic grants some subscriptions a banked reset that refills usage windows at once (the
//! `cedar_ember` program). Claude Code reads them from its usage endpoint. The call is
//! undocumented; the shape below follows what Claude Code and other open-source clients read.
//! Zero-G only lists them: spending one is left to Claude Code itself.

use serde_json::Value;

use super::{auth, upstream, version};
use crate::provider::resets::{ResetCredit, ResetCredits, is_safe_id, plain_reason, unix_now};
use crate::server::settings::SettingsStore;

/// Where a Claude reset is spent: Zero-G only lists them.
const SPEND_IN: &str = "Claude Code";

/// Lists the account's resets.
pub(super) async fn list(
    store: &SettingsStore,
    provider: &str,
    credential: &str,
) -> Result<ResetCredits, String> {
    let credentials = load(store, provider, credential).await?;
    let mut resets = list_at(
        &upstream::HTTP_CLIENT,
        upstream::API_ROOT,
        &credentials.access_token,
        unix_now(),
    )
    .await?;
    resets.spend_in = Some(SPEND_IN.to_owned());
    Ok(resets)
}

/// Load the stored credential, refreshing it when needed.
async fn load(
    store: &SettingsStore,
    provider: &str,
    credential: &str,
) -> Result<auth::Credentials, String> {
    auth::load(store, provider, credential)
        .await
        .map_err(|_| "Unable to load Claude credentials".to_string())
}

/// Headers Claude Code sends; Anthropic lists resets for no other client.
fn with_headers(request: reqwest::RequestBuilder, token: &str) -> reqwest::RequestBuilder {
    request
        .bearer_auth(token)
        .header("anthropic-beta", "oauth-2025-04-20")
        .header(reqwest::header::ACCEPT, "application/json")
        .header(reqwest::header::USER_AGENT, version::user_agent())
}

/// Read the reset program from the usage endpoint at `root`.
async fn list_at(
    client: &reqwest::Client,
    root: &str,
    token: &str,
    now: i64,
) -> Result<ResetCredits, String> {
    let response = with_headers(
        client.get(format!("{root}/api/oauth/usage?cedar_ember=1&skip_spend=1")),
        token,
    )
    .timeout(std::time::Duration::from_secs(15))
    .send()
    .await
    .map_err(|_| "Claude reset request failed".to_string())?;
    if !response.status().is_success() {
        return Err(format!(
            "Claude reset request failed (HTTP {})",
            response.status().as_u16()
        ));
    }
    let body: Value = response
        .json()
        .await
        .map_err(|_| "Invalid Claude reset response".to_string())?;
    Ok(parse_grants(&body, now))
}

/// Turn the `cedar_ember` block into the shared reset list.
///
/// A grant that is spent, expired or malformed is left out: there is nothing to offer for it.
fn parse_grants(body: &Value, now: i64) -> ResetCredits {
    let Some(block) = body.get("cedar_ember").filter(|block| block.is_object()) else {
        return ResetCredits::default();
    };
    if block.get("eligible").and_then(Value::as_bool) == Some(false) {
        let reason = block
            .get("ineligible_reason")
            .and_then(Value::as_str)
            .map(plain_reason)
            .filter(|reason| !reason.is_empty());
        return ResetCredits {
            credits: Vec::new(),
            note: Some(reason.map_or_else(
                || "Anthropic does not offer resets to this account".to_string(),
                |reason| format!("Anthropic does not offer resets to this account ({reason})"),
            )),
            ..ResetCredits::default()
        };
    }
    let credits = block
        .get("grants")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|grant| parse_grant(grant, now))
        .collect();
    ResetCredits {
        credits,
        ..ResetCredits::default()
    }
}

/// One grant, or `None` when it is malformed, spent or expired.
fn parse_grant(grant: &Value, now: i64) -> Option<ResetCredit> {
    let id = grant.get("id")?.as_str().filter(|id| is_safe_id(id))?;
    let remaining = u32::try_from(grant.get("resets_left")?.as_u64()?).ok()?;
    if remaining == 0 {
        return None;
    }
    let expires_at = grant
        .get("ends_at")
        .and_then(Value::as_str)
        .and_then(crate::util::parse_rfc3339_unix);
    if expires_at.is_some_and(|expires| expires <= now) {
        return None;
    }
    let paused = grant.get("paused").and_then(Value::as_bool) == Some(true);
    let usable = grant.get("usable_now").and_then(Value::as_bool) == Some(true) && !paused;
    let label = grant
        .get("label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .unwrap_or("Limit reset");
    Some(ResetCredit {
        id: id.to_owned(),
        label: label.to_owned(),
        remaining,
        expires_at,
        usable,
        note: (!usable).then(|| {
            if paused {
                "Paused by Anthropic".to_string()
            } else {
                "Nothing to reset yet".to_string()
            }
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, http::StatusCode, routing::get};
    use serde_json::json;

    const NOW: i64 = 1_790_000_000;

    /// Mock Anthropic with one usable grant, one that clears nothing yet, and spent, expired and paused ones.
    async fn serve() -> String {
        let app = Router::new().route(
            "/api/oauth/usage",
            get(|| async {
                Json(json!({"five_hour": null, "cedar_ember": {
                    "eligible": true,
                    "grants": [
                        {"id": "fable-1", "label": "Fable reset", "resets_left": 2, "resets_total": 3,
                         "ends_at": "2027-01-15T00:00:00Z", "usable_now": true},
                        {"id": "weekly-1", "label": "Weekly reset", "resets_left": 1,
                         "ends_at": "2027-01-20T00:00:00Z", "usable_now": false},
                        {"id": "spent", "resets_left": 0, "usable_now": true},
                        {"id": "old", "resets_left": 1, "ends_at": "2020-01-01T00:00:00Z", "usable_now": true},
                        {"id": "paused", "resets_left": 1, "usable_now": true, "paused": true},
                        {"id": "bad id!", "resets_left": 1, "usable_now": true}
                    ],
                    "next_grant_id": "fable-1"
                }}))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let root = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        root
    }

    /// Only usable, unexpired, well-formed grants with resets left are offered, each with its expiry.
    #[tokio::test]
    async fn lists_grants_with_expiry_and_usability() {
        let root = serve().await;
        let resets = list_at(&reqwest::Client::new(), &root, "token", NOW)
            .await
            .unwrap();
        let summary: Vec<_> = resets
            .credits
            .iter()
            .map(|c| (c.id.as_str(), c.label.as_str(), c.remaining, c.usable))
            .collect();
        assert_eq!(
            summary,
            [
                ("fable-1", "Fable reset", 2, true),
                ("weekly-1", "Weekly reset", 1, false),
                ("paused", "Limit reset", 1, false),
            ]
        );
        assert_eq!(resets.credits[0].expires_at, Some(1_799_971_200));
        assert_eq!(resets.credits[0].note, None);
        assert_eq!(
            resets.credits[1].note.as_deref(),
            Some("Nothing to reset yet")
        );
        assert_eq!(
            resets.credits[2].note.as_deref(),
            Some("Paused by Anthropic")
        );
        assert_eq!(resets.note, None);
    }

    /// An account Anthropic does not offer resets to gets an explanation, not an error.
    #[test]
    fn explains_why_an_account_has_no_resets() {
        let resets = parse_grants(
            &json!({"cedar_ember": {"eligible": false, "ineligible_reason": "surface", "grants": []}}),
            NOW,
        );
        assert!(resets.credits.is_empty());
        assert_eq!(
            resets.note.as_deref(),
            Some("Anthropic does not offer resets to this account (surface)")
        );
        // No program block at all means the account has none, with nothing to explain.
        let none = parse_grants(&json!({"cedar_ember": null, "five_hour": null}), NOW);
        assert!(none.credits.is_empty() && none.note.is_none());
    }

    /// A refusal status from Anthropic becomes a clear error, never an empty list.
    #[tokio::test]
    async fn explains_refusals() {
        let app = Router::new().route(
            "/api/oauth/usage",
            get(|| async { StatusCode::TOO_MANY_REQUESTS }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let limited = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let error = list_at(&reqwest::Client::new(), &limited, "token", NOW)
            .await
            .unwrap_err();
        assert!(error.contains("429"), "{error}");
    }
}
