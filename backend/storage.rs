// `toasty::Model` expands `#[index]` and `#[unique]` fields into underscore-prefixed helpers.
#![allow(clippy::used_underscore_items)]

/// Persisted inference request and response metadata.
#[derive(Debug, toasty::Model)]
#[table = "request_logs"]
pub(crate) struct RequestLog {
    /// Auto-generated log identifier.
    #[key]
    #[auto]
    pub id: i64,
    /// Request creation timestamp.
    #[index]
    pub created_at: i64,
    /// Provider serving the request.
    pub provider: String,
    /// Requested model identifier.
    pub model: String,
    /// Request route; indexed because AGY observations look up duplicates by path.
    #[index]
    pub path: String,
    /// HTTP response status.
    pub status: i64,
    /// Request duration in milliseconds.
    pub latency_ms: i64,
    /// Reported input token count, when available.
    pub input_tokens: Option<i64>,
    /// Reported output token count, when available.
    pub output_tokens: Option<i64>,
    /// Authenticated virtual key identity at request time.
    pub virtual_key_id: Option<String>,
    /// Authenticated virtual key name at request time.
    pub virtual_key_name: Option<String>,
    /// Successfully selected provider credential identity.
    pub credential_id: Option<String>,
    /// Successfully selected provider credential name at request time.
    pub credential_name: Option<String>,
}

/// Captured request and response bodies, zstd-compressed and kept apart so
/// metadata scans stay small.
#[derive(Debug, toasty::Model)]
#[table = "request_log_payloads"]
pub(crate) struct RequestLogBody {
    /// Identifier of the owning request log.
    #[key]
    pub log_id: i64,
    /// Creation timestamp copied from the owning log, used for retention.
    #[index]
    pub created_at: i64,
    /// zstd-compressed request body.
    pub request_body: Vec<u8>,
    /// zstd-compressed response body.
    pub response_body: Vec<u8>,
}

/// Retention-maintained log filter dimension and identity-name snapshot.
#[derive(Debug, toasty::Model)]
#[table = "log_filter_options"]
pub(crate) struct LogFilterOption {
    /// Unambiguous encoding of kind, value, and name.
    #[key]
    pub id: String,
    /// Dimension discriminator.
    pub kind: FilterKind,
    /// Dimension value or stable identity.
    pub value: String,
    /// Identity name, or empty for non-identity dimensions.
    pub name: String,
    /// Most recent request having this exact option.
    #[index]
    pub last_seen: i64,
}

/// Filter dimension, stored as the integer the 0004 migration defined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, toasty::Embed)]
pub(crate) enum FilterKind {
    /// Provider identifier.
    #[column(variant = 0)]
    Provider,
    /// Model identifier.
    #[column(variant = 1)]
    Model,
    /// Request path; named to avoid the `Path` associated type Toasty generates.
    #[column(variant = 2)]
    RequestPath,
    /// Virtual key identity.
    #[column(variant = 3)]
    VirtualKey,
    /// Provider credential identity.
    #[column(variant = 4)]
    Credential,
}

/// Named application setting.
#[derive(Debug, toasty::Model)]
#[table = "settings"]
pub(crate) struct Setting {
    /// Setting key.
    #[key]
    pub name: String,
    /// Serialized setting value.
    pub value: String,
}

/// Encrypted secret stored under a named key.
#[derive(Debug, toasty::Model)]
#[table = "secrets"]
pub(crate) struct Secret {
    /// Secret key.
    #[key]
    pub name: String,
    /// Encrypted secret bytes.
    pub value: Vec<u8>,
}

/// Virtual API key and its access restrictions.
#[derive(Debug, toasty::Model)]
#[table = "virtual_keys"]
pub(crate) struct VirtualKey {
    /// Virtual key identifier.
    #[key]
    pub id: String,
    /// Human-readable key name.
    pub name: String,
    /// Unique hash used to authenticate the key.
    #[unique]
    pub key_hash: Vec<u8>,
    /// Serialized provider restrictions.
    pub providers: String,
    /// Serialized model restrictions.
    pub models: String,
    /// Key creation timestamp.
    pub created_at: i64,
    /// Optional expiration and revocation times in Unix seconds.
    pub expires_at: Option<i64>,
    /// Time at which the key was revoked.
    pub revoked_at: Option<i64>,
    /// Optional maximum total tokens (`input + output`) allowed per window.
    pub token_limit: Option<i64>,
    /// Optional recurring window duration in seconds; `None` means a lifetime limit.
    pub token_limit_window_secs: Option<i64>,
    /// Total tokens consumed in the current window.
    pub tokens_used: i64,
    /// Start timestamp in Unix seconds of the current token usage window.
    pub tokens_window_start: Option<i64>,
}

/// Persisted provider configuration.
#[derive(Debug, toasty::Model)]
#[table = "providers"]
pub(crate) struct ProviderRecord {
    /// Provider identifier.
    #[key]
    pub id: String,
    /// Human-readable provider name.
    pub name: String,
    /// Provider implementation kind.
    pub kind: String,
    /// Upstream base URL.
    pub base_url: String,
    /// Whether the provider connects to a keyless upstream.
    pub keyless: bool,
    /// Whether the provider has been deleted.
    pub deleted: bool,
}

/// Credential selection metadata for a provider.
#[derive(Debug, toasty::Model)]
#[table = "provider_credentials"]
pub(crate) struct ProviderCredential {
    /// Credential identifier.
    #[key]
    pub id: String,
    /// Identifier of the owning provider.
    #[index]
    pub provider_id: String,
    /// Human-readable credential name.
    pub name: String,
    /// Relative selection weight.
    pub weight: i64,
    /// Whether the credential can be selected.
    pub enabled: bool,
}
