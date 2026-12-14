/// Authenticated CLI observation ingestion.
mod agy;
/// Dashboard authentication routes.
pub(crate) mod dashboard_auth;
/// Dashboard authentication environment configuration.
pub(crate) mod dashboard_auth_config;
/// Health probe endpoint.
mod health;
/// Unified public inference API.
pub(crate) mod inference;
/// Cached provider model discovery.
pub(crate) mod model_catalog;
/// Model metadata settings and synchronization.
pub(crate) mod model_setting;
/// Request logging and dashboard metrics.
pub(crate) mod observability;
/// `OpenAPI` document endpoint.
mod openapi;
/// API reference endpoint.
mod redoc;
/// Persistent settings and API keys.
pub(crate) mod settings;
/// Embedded dashboard asset serving.
mod web;

use axum::Router;
use axum::routing::get;
use dashboard_auth::{__path_current_user, __path_logout, __path_logout_post, DashboardUser};
use health::__path_health_handler;
use openapi::__path_openapi;
use redoc::__path_redoc;
use tower_http::cors::{Any, CorsLayer};
use web::__path_index;

use crate::provider::{self, registry};

/// Shared services used by server routes.
#[derive(Clone)]
pub(crate) struct AppState {
    /// Configured provider clients.
    pub(crate) providers: provider::Providers,
    /// Persistent settings and credentials.
    pub(crate) settings: settings::SettingsStore,
    /// Persistent request log database.
    pub(crate) database: crate::database::Database,
    /// Dashboard access protection.
    pub(crate) dashboard_auth: axum_auth_gate::Auth,
}

/// Health and API reference operations.
#[derive(utoipa::OpenApi)]
#[openapi(
    paths(
        index,
        health_handler,
        redoc,
        openapi,
        current_user,
        logout,
        logout_post
    ),
    components(schemas(DashboardUser))
)]
pub(crate) struct Api;

/// Assemble public provider routes and protected dashboard routes.
pub(crate) fn create_router(state: AppState) -> Router {
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any)
        .allow_private_network(true);

    let dashboard = Router::new()
        .route("/", get(web::index))
        .route("/redoc", get(redoc::redoc))
        .route("/api/openapi.json", get(openapi::openapi))
        .route(
            "/api/dashboard",
            get(observability::dashboard).with_state(state.database.clone()),
        )
        .route(
            "/api/logs",
            get(observability::logs).with_state(state.database.clone()),
        )
        .route(
            "/api/logs/{id}",
            get(observability::log_detail).with_state(state.database.clone()),
        )
        .route(
            "/api/settings",
            get(settings::get_settings)
                .with_state(state.settings.clone())
                .merge(
                    axum::routing::put(settings::put_settings).with_state(state.settings.clone()),
                ),
        )
        .route(
            "/api/keys",
            get(settings::list_keys)
                .post(settings::create_key)
                .with_state(state.settings.clone()),
        )
        .route(
            "/api/keys/{id}",
            axum::routing::patch(settings::update_key).with_state(state.settings.clone()),
        )
        .route(
            "/api/keys/{id}/revoke",
            axum::routing::post(settings::revoke_key).with_state(state.settings.clone()),
        )
        .route(
            "/api/keys/{id}/unrevoke",
            axum::routing::post(settings::unrevoke_key).with_state(state.settings.clone()),
        )
        .route(
            "/api/keys/{id}/reset-usage",
            axum::routing::post(settings::reset_key_usage).with_state(state.settings.clone()),
        )
        .route("/api/auth/user", get(dashboard_auth::current_user))
        .merge(registry::router(state.settings.clone()))
        .merge(provider::dashboard_router(&state))
        .merge(model_catalog::router(state.clone()))
        .fallback(get(web::fallback));
    let dashboard = state.dashboard_auth.protect(dashboard);

    Router::new()
        .route("/health", get(health::health_handler))
        .route(
            "/auth/logout",
            get(dashboard_auth::logout).post(dashboard_auth::logout_post),
        )
        .merge(inference::router(&state))
        .layer(axum::middleware::from_fn_with_state(
            state.database.clone(),
            observability::capture,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            inference::authenticate_post,
        ))
        .merge(agy::router(&state))
        .layer(cors)
        .with_state(state)
        .merge(dashboard)
        .layer(axum::middleware::from_fn(
            |req: axum::extract::Request, next: axum::middleware::Next| async move {
                let method = req.method().clone();
                let uri = req.uri().path().to_owned();
                tracing::info!("--> {method} {uri}");
                let resp = next.run(req).await;
                tracing::info!("<-- {method} {uri} {}", resp.status());
                resp
            },
        ))
}

/// Construct an OpenAI-compatible error object.
pub(crate) fn error_body(message: &str, error_type: &str, code: Option<&str>) -> serde_json::Value {
    serde_json::json!({
        "error": {
            "message": message,
            "type": error_type,
            "param": null,
            "code": code
        }
    })
}

/// Whether a failed `to_bytes` read hit its size limit, rather than the client
/// or a proxy cutting the upload short.
pub(crate) fn body_over_limit(err: &axum::Error) -> bool {
    let mut source = std::error::Error::source(err);
    while let Some(err) = source {
        if err.is::<http_body_util::LengthLimitError>() {
            return true;
        }
        source = err.source();
    }
    false
}

/// API reference access and contract checks.
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use axum::body::{Body, to_bytes};
    use axum::http::{Request, StatusCode, header};
    use tower::ServiceExt;

    /// Only a size-limit failure counts as an oversized body; a broken upload does not.
    #[tokio::test]
    async fn distinguishes_oversized_from_interrupted_bodies() {
        let oversized = to_bytes(Body::from(vec![0_u8; 10]), 5).await.unwrap_err();
        assert!(body_over_limit(&oversized));
        let chunks = futures_util::stream::iter([
            Ok(axum::body::Bytes::from_static(b"partial")),
            Err(std::io::Error::other("connection reset")),
        ]);
        let interrupted = to_bytes(Body::from_stream(chunks), 1024).await.unwrap_err();
        assert!(!body_over_limit(&interrupted));
    }

    /// The reference and its contract require dashboard authentication.
    #[tokio::test]
    async fn api_reference_requires_dashboard_authentication() {
        let database = crate::database::Database::open(":memory:").await.unwrap();
        let settings = settings::SettingsStore::new(
            database.clone(),
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
        )
        .await
        .unwrap();
        let app = create_router(AppState {
            providers: provider::Providers::new(),
            settings,
            database,
            dashboard_auth: dashboard_auth_config::test_auth().await,
        });
        for path in ["/", "/redoc", "/api/openapi.json", "/redoc.standalone.js"] {
            let request = Request::builder()
                .uri(path)
                .header(header::HOST, "127.0.0.1:8080")
                .body(Body::empty())
                .unwrap();
            assert_eq!(
                app.clone().oneshot(request).await.unwrap().status(),
                StatusCode::UNAUTHORIZED
            );
        }
        for method in ["GET", "POST"] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri("/auth/logout")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            if method == "GET" {
                assert_eq!(response.status(), StatusCode::SEE_OTHER);
                assert_eq!(
                    response
                        .headers()
                        .get_all(header::SET_COOKIE)
                        .iter()
                        .count(),
                    2
                );
            } else {
                assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            }
        }
        let retired = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/observability")
                    .header(header::HOST, "127.0.0.1:8080")
                    .header(header::AUTHORIZATION, "Basic dGVzdDp0ZXN0")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(retired.status(), StatusCode::NOT_FOUND);
        let request = Request::builder()
            .uri("/api/openapi.json")
            .header(header::HOST, "127.0.0.1:8080")
            .header(header::AUTHORIZATION, "Basic dGVzdDp0ZXN0")
            .body(Body::empty())
            .unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 1_000_000).await.unwrap();
        let document: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            document.pointer("/paths/~1api~1settings/get/operationId"),
            Some(&serde_json::json!("getSettings"))
        );
        assert_eq!(
            document.pointer("/paths/~1v1~1models/get/operationId"),
            Some(&serde_json::json!("listInferenceModels"))
        );
    }

    /// Reject unauthenticated requests without waiting for their body.
    #[tokio::test]
    async fn inference_authentication_precedes_body_capture() {
        let database = crate::database::Database::open(":memory:").await.unwrap();
        let settings = settings::SettingsStore::new(
            database.clone(),
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
        )
        .await
        .unwrap();
        let app = create_router(AppState {
            providers: provider::Providers::new(),
            settings,
            database,
            dashboard_auth: dashboard_auth_config::test_auth().await,
        });
        for authorization in [None, Some("Bearer invalid")] {
            let mut builder = Request::builder()
                .method("POST")
                .uri("/v1/chat/completions");
            if let Some(value) = authorization {
                builder = builder.header(header::AUTHORIZATION, value);
            }
            let body = Body::from_stream(futures_util::stream::pending::<
                Result<axum::body::Bytes, std::convert::Infallible>,
            >());
            let response = tokio::time::timeout(
                std::time::Duration::from_secs(1),
                app.clone().oneshot(builder.body(body).unwrap()),
            )
            .await
            .expect("authentication must not wait for an unauthenticated body")
            .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
    }
}
