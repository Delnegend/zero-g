//! OpenAI-compatible gateway server and dashboard API.

/// `OpenAPI` contract for the public and dashboard APIs.
mod contract;
/// Database connection and transaction retry support.
mod database;
/// OpenAI-compatible chat wire types.
mod openai;
/// Upstream provider implementations.
mod provider;
/// Responses API wire types and chat conversion.
mod responses;
/// HTTP server routes and state.
mod server;
/// Persistent database models.
mod storage;
/// Shared encoding helpers.
mod util;

use std::net::SocketAddr;
use std::process::ExitCode;

use tracing::{Level, error, info, warn};
use tracing_subscriber::FmtSubscriber;

use crate::database::Database;
use crate::provider::Providers;
use crate::server::observability::prune_expired;
use crate::server::settings::SettingsStore;
use crate::server::{AppState, create_router};

/// Failures while configuring or serving the proxy.
#[derive(Debug, thiserror::Error)]
enum ServerError {
    /// Dashboard authentication could not be configured.
    #[error("{0}")]
    DashboardAuth(String),
    /// The configured bind address could not be parsed.
    #[error("Invalid bind address: {0}")]
    InvalidBindAddress(#[source] std::net::AddrParseError),
    /// The vacuum interval could not be parsed.
    #[error("Invalid ZERO_G_VACUUM_INTERVAL_HOURS: {0}")]
    InvalidVacuumInterval(String),
    /// The listening socket could not be bound.
    #[error("Failed to bind to {addr}: {source}")]
    Bind {
        /// Address that failed to bind.
        addr: SocketAddr,
        /// Underlying socket error.
        #[source]
        source: std::io::Error,
    },
    /// The HTTP server terminated with an I/O error.
    #[error("Server terminated with error: {0}")]
    Serve(#[source] std::io::Error),
}

/// Exports the `OpenAPI` document when requested, otherwise starts the service.
#[tokio::main]
async fn main() -> ExitCode {
    if std::env::args_os().nth(1).is_some() {
        eprintln!("zero-g is a web service and does not accept command-line arguments");
        return ExitCode::from(2);
    }
    if let Some(path) = std::env::var_os("ZERO_G_OPENAPI_OUTPUT") {
        let result = contract::openapi()
            .to_pretty_json()
            .map_err(|error| error.to_string())
            .and_then(|json| std::fs::write(path, json).map_err(|error| error.to_string()));
        return match result {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("OpenAPI export failed: {error}");
                ExitCode::FAILURE
            }
        };
    }
    dotenvy::dotenv().ok();
    let subscriber = FmtSubscriber::builder()
        .with_max_level(Level::INFO)
        .with_target(false)
        .finish();
    let _ = tracing::subscriber::set_global_default(subscriber);

    let (settings, database) = match open_stores().await {
        Ok(stores) => stores,
        Err(e) => {
            error!("Storage error: {e}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(e) = run_server(settings, database).await {
        error!("Server error: {e}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

/// Hours between scheduled vacuums when `ZERO_G_VACUUM_INTERVAL_HOURS` is not set.
const DEFAULT_VACUUM_INTERVAL_HOURS: u64 = 24;

/// The scheduled vacuum interval from `ZERO_G_VACUUM_INTERVAL_HOURS`: a whole number of hours,
/// the default when unset or empty, and `None` (no schedule) for `0`.
fn parse_vacuum_interval(value: Option<&str>) -> Result<Option<std::time::Duration>, String> {
    let hours = match value.map(str::trim).filter(|value| !value.is_empty()) {
        None => DEFAULT_VACUUM_INTERVAL_HOURS,
        Some(value) => value
            .parse::<u64>()
            .map_err(|_| format!("{value:?} is not a whole number of hours (0 turns it off)"))?,
    };
    Ok((hours != 0).then(|| std::time::Duration::from_secs(hours.saturating_mul(3600))))
}

/// Rewrites the database file to reclaim deleted space and logs the outcome. A failed vacuum
/// only costs the space it would have returned, so it is a warning, not an error.
async fn vacuum(database: &Database) {
    let started = std::time::Instant::now();
    match database.vacuum().await {
        Ok(()) => info!("Vacuumed the database in {:.1?}", started.elapsed()),
        Err(err) => warn!("Could not vacuum the database: {err}"),
    }
}

/// Opens settings and the database, applies the configured retention, then
/// vacuums the database so the pruned rows give their space back.
async fn open_stores() -> Result<(SettingsStore, Database), String> {
    let path = std::env::var("ZERO_G_LOG_DB").unwrap_or_else(|_| "zero-g.db".into());
    let key = std::env::var("ZERO_G_ENCRYPTION_KEY")
        .map_err(|_| "ZERO_G_ENCRYPTION_KEY is required".to_string())?;
    let database = Database::open(&path).await?;
    let settings = SettingsStore::new(database.clone(), &key).await?;
    prune_expired(&database).await?;
    vacuum(&database).await;
    Ok((settings, database))
}

/// Constructs shared HTTP state and configures dashboard authentication.
async fn init_state(settings: SettingsStore, database: Database) -> Result<AppState, ServerError> {
    let dashboard_auth = crate::server::dashboard_auth_config::from_env()
        .await
        .map_err(ServerError::DashboardAuth)?;

    Ok(AppState {
        providers: Providers::new(),
        settings,
        database,
        dashboard_auth,
    })
}

/// Logs the listening address and inference route format.
fn log_endpoints(addr: SocketAddr) {
    info!("zero-g AI gateway running at http://{addr}");
    info!("  Inference routes: http://{addr}/v1");
}
/// Waits for an interrupt or, on Unix, a termination signal.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::SignalKind;
        match tokio::signal::unix::signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {},
                    _ = term.recv() => {},
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// Serves the router until shutdown.
async fn bind_and_serve(addr: SocketAddr, app: axum::Router) -> Result<(), ServerError> {
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|source| ServerError::Bind { addr, source })?;

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(ServerError::Serve)?;

    Ok(())
}

/// Configures the listener and background tasks.
async fn run_server(settings: SettingsStore, database: Database) -> Result<(), ServerError> {
    let bind: String = std::env::var("ZERO_G_BIND")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "127.0.0.1:8080".into());
    let addr = bind.parse().map_err(ServerError::InvalidBindAddress)?;
    let vacuum_every = parse_vacuum_interval(
        std::env::var("ZERO_G_VACUUM_INTERVAL_HOURS")
            .ok()
            .as_deref(),
    )
    .map_err(ServerError::InvalidVacuumInterval)?;
    let state = init_state(settings, database).await?;
    tokio::spawn(crate::server::model_setting::run_background(state.clone()));
    tokio::spawn(crate::provider::codex::version::run_background());
    tokio::spawn(crate::provider::claude::version::run_background());
    let database = state.database.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(3600));
        interval.tick().await;
        loop {
            interval.tick().await;
            if let Err(err) = prune_expired(&database).await {
                error!("Could not prune expired request logs: {err}");
            }
        }
    });
    if let Some(every) = vacuum_every {
        let database = state.database.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(every);
            // A slow vacuum must not be followed by a burst of catch-up runs.
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            // The first tick is immediate and the start already vacuumed.
            interval.tick().await;
            loop {
                interval.tick().await;
                vacuum(&database).await;
            }
        });
    }
    log_endpoints(addr);
    let app = create_router(state);
    bind_and_serve(addr, app).await
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::parse_vacuum_interval;

    /// Unset or empty means daily, `0` turns the schedule off, anything else is whole hours.
    #[test]
    fn vacuum_interval_defaults_to_daily_and_zero_turns_it_off() {
        let day = Some(Duration::from_hours(24));
        assert_eq!(parse_vacuum_interval(None), Ok(day));
        assert_eq!(parse_vacuum_interval(Some("")), Ok(day));
        assert_eq!(parse_vacuum_interval(Some("  ")), Ok(day));
        assert_eq!(parse_vacuum_interval(Some("0")), Ok(None));
        assert_eq!(
            parse_vacuum_interval(Some(" 6 ")),
            Ok(Some(Duration::from_hours(6)))
        );
    }

    /// A value that is not a whole number of hours is refused rather than guessed.
    #[test]
    fn vacuum_interval_rejects_what_is_not_whole_hours() {
        for bad in ["daily", "1.5", "-1", "6h"] {
            let error = parse_vacuum_interval(Some(bad)).unwrap_err();
            assert!(error.contains(bad), "{error}");
        }
    }

    /// An absurd interval saturates instead of overflowing.
    #[test]
    fn vacuum_interval_does_not_overflow() {
        assert!(parse_vacuum_interval(Some("18446744073709551615")).is_ok());
    }
}
