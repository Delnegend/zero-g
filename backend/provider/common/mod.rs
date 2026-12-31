/// Normalized model metadata shared with the dashboard catalog.
pub(crate) mod catalog;
/// In-process cooldowns for rate-limited credentials.
pub(crate) mod cooldown;
/// Shared upstream error classification.
pub(crate) mod errors;
/// Shared credential-pool selection and per-account catalog caching.
pub(crate) mod pool;
/// Helpers for OpenAI-compatible proxy responses and permissions.
pub(crate) mod proxy;
/// Request-scoped, non-secret identity snapshots for observability.
pub(crate) mod request_identity;
/// Scoped identities for upstream session affinity.
pub(crate) mod session;
/// Incremental upstream SSE frame decoding.
pub(crate) mod stream;
/// Decoded upstream events rendered as `OpenAI` chat or Responses output.
pub(crate) mod translation;
/// Client versions Zero-G's own upstream calls claim to be.
pub(crate) mod version;

use crate::openai::Model;
use crate::provider::{quota, registry, resets};
use crate::server::{AppState, settings::SettingsStore};
use axum::Router;

/// Operations implemented by each provider backend.
pub(crate) trait Provider {
    /// Static identity and capabilities of this backend.
    const DESCRIPTOR: ProviderDescriptor;
    /// Builds the provider's request router.
    fn router(settings: &SettingsStore) -> Router<AppState>;
    /// Discovers models for a configured provider.
    async fn discover(
        state: &AppState,
        provider: &registry::Provider,
    ) -> Result<Vec<Model>, String>;

    /// Discovers models allowed by the virtual key.
    async fn discover_permitted(
        state: &AppState,
        provider: &registry::Provider,
        permissions: &crate::server::settings::Permissions,
    ) -> Result<Vec<Model>, String> {
        let mut models = Self::discover(state, provider).await?;
        models.retain(|model| permissions.allows_model(&model.id));
        Ok(models)
    }
}

/// Provider backend capable of reporting credential quota.
pub(crate) trait QuotaProvider {
    /// Fetches quota for the named provider and credential. Callers must already
    /// have verified that the credential belongs to a provider of this kind.
    async fn quota(
        store: &SettingsStore,
        provider: &str,
        credential: &str,
    ) -> Result<quota::QuotaSnapshot, String>;
}

/// Provider backend that holds banked quota resets.
pub(crate) trait ResetProvider {
    /// Lists the resets for the named provider and credential. Callers must already
    /// have verified that the credential belongs to a provider of this kind.
    async fn list_resets(
        store: &SettingsStore,
        provider: &str,
        credential: &str,
    ) -> Result<resets::ResetCredits, String>;
    /// Spends one reset. The backend checks that it is still available first.
    async fn redeem_reset(
        store: &SettingsStore,
        provider: &str,
        credential: &str,
        reset: &str,
    ) -> Result<resets::RedeemResult, String>;
}

/// Provider backend exposing dashboard-specific routes.
pub(crate) trait DashboardProvider {
    /// Builds dashboard routes bound to application state.
    fn dashboard_router(state: AppState) -> Router;
}

/// Provider identity and authentication options.
///
/// The flags are independent facts about a provider kind, not states of one thing.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Copy, serde::Serialize, utoipa::ToSchema)]
pub(crate) struct ProviderDescriptor {
    /// Stable provider kind identifier.
    pub(crate) value: &'static str,
    /// Display name for the provider kind, when different from its fixed name.
    #[schema(required = true)]
    pub(crate) label: Option<&'static str>,
    /// Whether OAuth credentials are supported.
    pub(crate) oauth: bool,
    /// Whether API key credentials are supported.
    pub(crate) api_key: bool,
    /// Whether asking again can change the usage shown. False when the dashboard only reads
    /// numbers Zero-G already holds, so a refresh button would do nothing.
    pub(crate) usage_refreshable: bool,
    /// Fixed provider instance identifier, when applicable.
    #[schema(required = true)]
    pub(crate) fixed_id: Option<&'static str>,
    /// Fixed provider instance name, when applicable.
    #[schema(required = true)]
    pub(crate) fixed_name: Option<&'static str>,
    /// Whether requests can be sent without credentials.
    #[serde(skip)]
    pub(crate) keyless: bool,
    /// Default upstream base URL, if supplied by the backend.
    #[serde(skip)]
    pub(crate) default_base_url: Option<&'static str>,
}
