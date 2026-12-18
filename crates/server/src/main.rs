use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use taskpacifist_server::{backup, build_router, open_state_with_hardening};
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
        hook_timeout_ms = hardening.hook_timeout_ms,
        request_timeout_ms = hardening.request_timeout_ms,
        shutdown_timeout_secs = hardening.shutdown_timeout_secs,
        "hardening configuration loaded"
    );
    if let Ok(backup_dir) = std::env::var("TASKPACIFIST_BACKUP_DIR")
        && !backup_dir.trim().is_empty()
    {
        let keep = std::env::var("TASKPACIFIST_BACKUP_KEEP")
            .ok()
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(5);
        match backup::backup_database(&db_path, Path::new(backup_dir.trim()), keep) {
            Ok(Some(path)) => {
                tracing::info!(backup = %path.display(), "database backup created");
            }
            Ok(None) => {
                tracing::info!("database backup skipped (no existing database file)");
            }
            Err(err) => {
                tracing::error!(error = %err, "failed to back up database");
                std::process::exit(1);
            }
        }
    }
    let state = match open_state_with_hardening(&db_path, tokens, timezone, hardening).await {
        Ok(state) => state,
        Err(err) => {
            tracing::error!(error = ?err, "failed to initialize server");
            std::process::exit(1);
        }
    };
    let metrics = state.metrics.clone();
    let shutdown_timeout = Duration::from_secs(state.hardening.shutdown_timeout_secs);
    let router = build_router(state);

    let listener = match TcpListener::bind(&addr).await {
        Ok(listener) => listener,
        Err(err) => {
            tracing::error!(error = %err, "failed to bind {addr}");
            std::process::exit(1);
        }
    };
    tracing::info!("taskpacifist server listening on http://{addr} (db: {db_path})");
    if let Err(err) = axum::serve(listener, router)
        .with_graceful_shutdown(shutdown_signal())
        .await
    {
        tracing::error!(error = %err, "server error");
        std::process::exit(1);
    }
    let deadline = tokio::time::Instant::now() + shutdown_timeout;
    while metrics.snapshot().in_flight > 0 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let remaining = metrics.snapshot().in_flight;
    if remaining > 0 {
        tracing::warn!(
            in_flight = remaining,
            "shutdown timeout reached with requests still running"
        );
    } else {
        tracing::info!("server stopped");
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(err) = tokio::signal::ctrl_c().await {
            tracing::error!(error = %err, "failed to listen for Ctrl-C");
        }
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(err) => {
                tracing::error!(error = %err, "failed to listen for SIGTERM");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
    tracing::info!("shutdown signal received");
}
