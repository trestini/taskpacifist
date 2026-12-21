use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use tokio::net::TcpListener;
use tracing_subscriber::{EnvFilter, fmt};

use crate::hardening::HardeningConfig;
use crate::{backup, build_router, open_state_with_hardening};

#[derive(Debug, Clone)]
pub struct ServerOptions {
    pub addr: String,
    pub db_path: String,
    pub timezone: String,
    pub tokens: HashMap<String, String>,
    pub backup_dir: Option<String>,
    pub backup_keep: usize,
    pub hardening: HardeningConfig,
}

impl ServerOptions {
    pub fn from_env() -> Self {
        let backup_dir = std::env::var("TASKPACIFIST_BACKUP_DIR")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        let backup_keep = std::env::var("TASKPACIFIST_BACKUP_KEEP")
            .ok()
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(5);
        Self {
            addr: std::env::var("TASKPACIFIST_ADDR")
                .unwrap_or_else(|_| "127.0.0.1:8080".to_string()),
            db_path: std::env::var("TASKPACIFIST_DB")
                .unwrap_or_else(|_| "taskpacifist.db".to_string()),
            timezone: std::env::var("TASKPACIFIST_TIMEZONE").unwrap_or_else(|_| "UTC".to_string()),
            tokens: parse_tokens(),
            backup_dir,
            backup_keep,
            hardening: HardeningConfig::from_env(),
        }
    }
}

pub fn parse_tokens() -> HashMap<String, String> {
    let mut tokens = HashMap::new();
    if let Ok(token) = std::env::var("TASKPACIFIST_TOKEN") {
        let token = token.trim();
        if !token.is_empty() {
            tokens.insert(token.to_string(), "default".to_string());
        }
    }
    if let Ok(list) = std::env::var("TASKPACIFIST_TOKENS") {
        merge_tokens(&mut tokens, &list);
    }
    tokens
}

pub fn merge_tokens(tokens: &mut HashMap<String, String>, list: &str) {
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

#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error("failed to back up database: {0}")]
    Backup(String),
    #[error("failed to initialize server: {0}")]
    Init(String),
    #[error("failed to bind {addr}: {source}")]
    Bind {
        addr: String,
        source: std::io::Error,
    },
    #[error("server error: {0}")]
    Serve(#[from] std::io::Error),
}

pub fn init_tracing() {
    let _ = fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .try_init();
}

pub async fn run_server(options: ServerOptions) -> Result<(), ServerError> {
    init_tracing();

    if options.tokens.is_empty() {
        tracing::warn!("no bearer tokens configured; authentication is disabled");
    }

    let hardening = options.hardening;
    tracing::info!(
        rate_limit_rps = hardening.rate_limit_rps,
        rate_limit_burst = hardening.rate_limit_burst,
        max_body_bytes = hardening.max_body_bytes,
        audit_enabled = hardening.audit_enabled,
        hook_timeout_ms = hardening.hook_timeout_ms,
        request_timeout_ms = hardening.request_timeout_ms,
        shutdown_timeout_secs = hardening.shutdown_timeout_secs,
        cors_origin = hardening.cors_origin.as_deref().unwrap_or("disabled"),
        "hardening configuration loaded"
    );
    if let Some(backup_dir) = options.backup_dir.as_deref() {
        match backup::backup_database(&options.db_path, Path::new(backup_dir), options.backup_keep)
        {
            Ok(Some(path)) => {
                tracing::info!(backup = %path.display(), "database backup created");
            }
            Ok(None) => {
                tracing::info!("database backup skipped (no existing database file)");
            }
            Err(err) => return Err(ServerError::Backup(err)),
        }
    }
    let state = open_state_with_hardening(
        &options.db_path,
        options.tokens,
        options.timezone,
        hardening,
    )
    .await
    .map_err(|err| ServerError::Init(format!("{err:?}")))?;
    let metrics = state.metrics.clone();
    let shutdown_timeout = Duration::from_secs(state.hardening.shutdown_timeout_secs);
    let router = build_router(state);

    let listener = TcpListener::bind(&options.addr)
        .await
        .map_err(|source| ServerError::Bind {
            addr: options.addr.clone(),
            source,
        })?;
    tracing::info!(
        "taskpacifist server listening on http://{} (db: {})",
        options.addr,
        options.db_path
    );
    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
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
    Ok(())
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
