use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use axum::http::{HeaderMap, header};
use chrono::Utc;
use taskpacifist_core::{TimeContext, parse_timezone};
use tokio::sync::Mutex;
use turso::Connection;

use crate::error::ApiError;
use crate::hardening::{HardeningConfig, Metrics, RateLimiter};
use crate::hooks::HookSession;

#[derive(Clone)]
pub struct AppState {
    pub db: Arc<Mutex<Connection>>,
    pub tokens: Arc<HashMap<String, String>>,
    pub default_profile: String,
    pub default_timezone: String,
    pub server_version: String,
    pub hook_sessions: Arc<Mutex<HashMap<String, HookSession>>>,
    pub hardening: HardeningConfig,
    pub rate_limiter: Arc<RateLimiter>,
    pub metrics: Arc<Metrics>,
    pub started_at: Instant,
}

impl AppState {
    pub fn authenticate(&self, headers: &HeaderMap) -> Result<String, ApiError> {
        if self.tokens.is_empty() {
            return Ok(self.default_profile.clone());
        }
        let header_value = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| ApiError::unauthorized("missing Authorization header"))?;
        let token = header_value
            .strip_prefix("Bearer ")
            .or_else(|| header_value.strip_prefix("bearer "))
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| ApiError::unauthorized("expected a Bearer token"))?;
        self.tokens
            .get(token)
            .cloned()
            .ok_or_else(|| ApiError::unauthorized("invalid token"))
    }

    pub fn time_context(
        &self,
        headers: &HeaderMap,
        config_timezone: Option<&str>,
    ) -> Result<TimeContext, ApiError> {
        let header_tz = headers
            .get("x-time-zone")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|v| !v.is_empty());
        let name = header_tz
            .or(config_timezone.filter(|v| !v.trim().is_empty()))
            .unwrap_or(self.default_timezone.as_str());
        let tz = parse_timezone(name)
            .map_err(|e| ApiError::validation_field("x-time-zone", "invalid_time_zone", e))?;
        Ok(TimeContext::new(Utc::now(), tz))
    }
}

pub fn config_timezone(values: &std::collections::BTreeMap<String, String>) -> Option<&str> {
    values.get("timezone").map(|s| s.as_str())
}
