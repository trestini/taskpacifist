pub mod config;
pub mod db;
pub mod error;
pub mod handlers;
pub mod hooks;
pub mod query;
pub mod state;

pub use state::AppState;

use std::collections::HashMap;
use std::sync::Arc;

use axum::Router;
use tokio::sync::Mutex;

pub fn build_router(state: AppState) -> Router {
    handlers::app(state)
}

pub async fn open_state(
    path: &str,
    tokens: HashMap<String, String>,
    default_timezone: String,
) -> Result<AppState, error::ApiError> {
    let database = turso::Builder::new_local(path)
        .build()
        .await
        .map_err(|e| error::ApiError::internal(format!("failed to open database: {e}")))?;
    let connection = database
        .connect()
        .map_err(|e| error::ApiError::internal(format!("failed to connect database: {e}")))?;
    db::init_schema(&connection).await?;
    Ok(AppState {
        db: Arc::new(Mutex::new(connection)),
        tokens: Arc::new(tokens),
        default_profile: "default".to_string(),
        default_timezone,
        server_version: env!("CARGO_PKG_VERSION").to_string(),
        hook_sessions: Arc::new(Mutex::new(HashMap::new())),
    })
}
