//! Claude Code subscription provider.
/// OAuth credential persistence and refresh.
mod auth;
/// Dashboard login API.
pub(crate) mod dashboard_login;
/// Account model discovery.
mod models;
pub(crate) use models::{catalog_info, catalog_reference};
/// Account subscription plan.
mod profile;
pub(crate) use profile::plan;
/// Anthropic Messages pass-through for Anthropic-format clients.
pub(crate) mod passthrough;
/// Subscription usage read from chat replies.
mod quota;
pub(crate) use quota::updated_at as usage_updated_at;
/// Banked limit resets.
mod resets;
/// Anthropic HTTP transport and credential selection.
mod upstream;
/// Claude Code version used for Zero-G's own Anthropic calls.
pub(crate) mod version;

/// Claude Code provider backend.
pub(crate) struct Backend;

impl super::common::Provider for Backend {
    const DESCRIPTOR: super::common::ProviderDescriptor = super::common::ProviderDescriptor {
        value: "claude",
        label: None,
        oauth: true,
        api_key: false,
        usage_refreshable: false,
        fixed_id: Some("claude"),
        fixed_name: Some("Claude Code"),
        keyless: false,
        default_base_url: None,
    };
    fn router(
        _settings: &crate::server::settings::SettingsStore,
    ) -> axum::Router<crate::server::AppState> {
        // Claude is served only by the Anthropic pass-through at `/v1/messages`.
        axum::Router::new()
    }
    async fn discover(
        state: &crate::server::AppState,
        provider: &super::registry::Provider,
    ) -> Result<Vec<crate::openai::Model>, String> {
        models::discover(state, provider, None).await
    }
}
impl super::common::DashboardProvider for Backend {
    fn dashboard_router(state: crate::server::AppState) -> axum::Router {
        dashboard_login::router(state)
    }
}

impl super::common::QuotaProvider for Backend {
    fn quota(
        _store: &crate::server::settings::SettingsStore,
        _provider: &str,
        credential: &str,
    ) -> impl Future<Output = Result<super::quota::QuotaSnapshot, String>> {
        std::future::ready(quota::fetch(credential))
    }
}

impl super::common::ResetProvider for Backend {
    async fn list_resets(
        store: &crate::server::settings::SettingsStore,
        provider: &str,
        credential: &str,
    ) -> Result<super::resets::ResetCredits, String> {
        resets::list(store, provider, credential).await
    }

    fn redeem_reset(
        _store: &crate::server::settings::SettingsStore,
        _provider: &str,
        _credential: &str,
        _reset: &str,
    ) -> impl Future<Output = Result<super::resets::RedeemResult, String>> {
        std::future::ready(Err(
            "Spend Claude resets in Claude Code itself; Zero-G only lists them".to_owned(),
        ))
    }
}
