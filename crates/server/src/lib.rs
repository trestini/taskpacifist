pub mod backup;
pub mod config;
pub mod cors;
pub mod db;
pub mod error;
pub mod handlers;
pub mod hardening;
pub mod hooks;
pub mod query;
pub mod server;
pub mod state;

pub use state::AppState;

use std::collections::HashMap;
use std::sync::Arc;

use axum::Router;
use tokio::sync::Mutex;

pub fn build_router(state: AppState) -> Router {
    let cors = cors::cors_layer(state.hardening.cors_origin.as_deref());
    let router = handlers::app(state);
    match cors {
        Some(layer) => router.layer(layer),
        None => router,
    }
}

pub async fn open_state(
    path: &str,
    tokens: HashMap<String, String>,
    default_timezone: String,
) -> Result<AppState, error::ApiError> {
    let hardening = hardening::HardeningConfig::from_env();
    open_state_with_hardening(path, tokens, default_timezone, hardening).await
}

pub async fn open_state_with_hardening(
    path: &str,
    tokens: HashMap<String, String>,
    default_timezone: String,
    hardening: hardening::HardeningConfig,
) -> Result<AppState, error::ApiError> {
    let database = turso::Builder::new_local(path)
        .build()
        .await
        .map_err(|e| error::ApiError::internal(format!("failed to open database: {e}")))?;
    let connection = database
        .connect()
        .map_err(|e| error::ApiError::internal(format!("failed to connect database: {e}")))?;
    db::init_schema(&connection).await?;
    let rate_limiter = Arc::new(hardening::RateLimiter::new(
        hardening.rate_limit_rps,
        hardening.rate_limit_burst,
    ));
    Ok(AppState {
        db: Arc::new(Mutex::new(connection)),
        tokens: Arc::new(tokens),
        default_profile: "default".to_string(),
        default_timezone,
        server_version: env!("CARGO_PKG_VERSION").to_string(),
        hook_sessions: Arc::new(Mutex::new(HashMap::new())),
        hardening,
        rate_limiter,
        metrics: Arc::new(hardening::Metrics::default()),
        started_at: std::time::Instant::now(),
    })
}
