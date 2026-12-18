use std::collections::HashMap;

use taskpacifist_server::{build_router, open_state_with_hardening};
use tokio::net::TcpListener;
use tracing_subscriber::{EnvFilter, fmt};

fn parse_tokens() -> HashMap<String, String> {
    let mut tokens = HashMap::new();
    if let Ok(token) = std::env::var("TASKPACIFIST_TOKEN") {
        let token = token.trim();
        if !token.is_empty() {
            tokens.insert(token.to_string(), "default".to_string());
        }
    }
    if let Ok(list) = std::env::var("TASKPACIFIST_TOKENS") {
        for item in list.split(',') {
            let item = item.trim();
            if item.is_empty() {
                continue;
            }
            let (token, profile) = item.split_once(':').unwrap_or((item, "default"));
            if !token.trim().is_empty() {
                tokens.insert(token.trim().to_string(), profile.trim().to_string());
            }
        }
    }
    tokens
}

#[tokio::main]
async fn main() {
    fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let addr = std::env::var("TASKPACIFIST_ADDR").unwrap_or_else(|_| "127.0.0.1:8080".to_string());
    let db_path =
        std::env::var("TASKPACIFIST_DB").unwrap_or_else(|_| "taskpacifist.db".to_string());
    let timezone = std::env::var("TASKPACIFIST_TIMEZONE").unwrap_or_else(|_| "UTC".to_string());
    let tokens = parse_tokens();
    if tokens.is_empty() {
        tracing::warn!("no bearer tokens configured; authentication is disabled");
    }

    let hardening = taskpacifist_server::hardening::HardeningConfig::from_env();
    tracing::info!(
        rate_limit_rps = hardening.rate_limit_rps,
        rate_limit_burst = hardening.rate_limit_burst,
        max_body_bytes = hardening.max_body_bytes,
        audit_enabled = hardening.audit_enabled,
        "hardening configuration loaded"
    );
    let state = match open_state_with_hardening(&db_path, tokens, timezone, hardening).await {
        Ok(state) => state,
        Err(err) => {
            tracing::error!(error = ?err, "failed to initialize server");
            std::process::exit(1);
        }
    };
    let router = build_router(state);

    let listener = match TcpListener::bind(&addr).await {
        Ok(listener) => listener,
        Err(err) => {
            tracing::error!(error = %err, "failed to bind {addr}");
            std::process::exit(1);
        }
    };
    tracing::info!("taskpacifist server listening on http://{addr} (db: {db_path})");
    if let Err(err) = axum::serve(listener, router).await {
        tracing::error!(error = %err, "server error");
        std::process::exit(1);
    }
}
