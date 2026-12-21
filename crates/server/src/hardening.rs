use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::Instant;

#[derive(Debug, Clone)]
pub struct HardeningConfig {
    pub max_body_bytes: usize,
    pub max_task_bytes: usize,
    pub max_import_bytes: usize,
    pub max_query_bytes: usize,
    pub max_config_bytes: usize,
    pub rate_limit_rps: f64,
    pub rate_limit_burst: f64,
    pub audit_enabled: bool,
    pub hook_timeout_ms: u64,
    pub hook_session_ttl_secs: u64,
    pub hook_max_sessions: usize,
    pub audit_max_entries: usize,
    pub request_timeout_ms: u64,
    pub shutdown_timeout_secs: u64,
    pub cors_origin: Option<String>,
}

impl Default for HardeningConfig {
    fn default() -> Self {
        Self {
            max_body_bytes: 16 * 1024 * 1024,
            max_task_bytes: 1024 * 1024,
            max_import_bytes: 16 * 1024 * 1024,
            max_query_bytes: 1024 * 1024,
            max_config_bytes: 256 * 1024,
            rate_limit_rps: 100.0,
            rate_limit_burst: 200.0,
            audit_enabled: true,
            hook_timeout_ms: 30_000,
            hook_session_ttl_secs: 300,
            hook_max_sessions: 1024,
            audit_max_entries: 10_000,
            request_timeout_ms: 60_000,
            shutdown_timeout_secs: 10,
            cors_origin: None,
        }
    }
}

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(default)
}

fn env_f64(name: &str, default: f64) -> f64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<f64>().ok())
        .unwrap_or(default)
}

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(default)
}

fn env_bool(name: &str, default: bool) -> bool {
    std::env::var(name)
        .ok()
        .map(|v| {
            !matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "no" | "off" | "n" | "f"
            )
        })
        .unwrap_or(default)
}

impl HardeningConfig {
    pub fn from_env() -> Self {
        let defaults = Self::default();
        let max_body_bytes = env_usize("TASKPACIFIST_MAX_BODY_BYTES", defaults.max_body_bytes);
        Self {
            max_body_bytes,
            max_task_bytes: env_usize("TASKPACIFIST_MAX_TASK_BYTES", defaults.max_task_bytes)
                .min(max_body_bytes),
            max_import_bytes: env_usize("TASKPACIFIST_MAX_IMPORT_BYTES", max_body_bytes)
                .min(max_body_bytes),
            max_query_bytes: env_usize("TASKPACIFIST_MAX_QUERY_BYTES", defaults.max_query_bytes)
                .min(max_body_bytes),
            max_config_bytes: env_usize("TASKPACIFIST_MAX_CONFIG_BYTES", defaults.max_config_bytes)
                .min(max_body_bytes),
            rate_limit_rps: env_f64("TASKPACIFIST_RATE_LIMIT_RPS", defaults.rate_limit_rps),
            rate_limit_burst: env_f64("TASKPACIFIST_RATE_LIMIT_BURST", defaults.rate_limit_burst),
            audit_enabled: env_bool("TASKPACIFIST_AUDIT", defaults.audit_enabled),
            hook_timeout_ms: env_u64("TASKPACIFIST_HOOK_TIMEOUT_MS", defaults.hook_timeout_ms),
            hook_session_ttl_secs: env_u64(
                "TASKPACIFIST_HOOK_SESSION_TTL_SECS",
                defaults.hook_session_ttl_secs,
            ),
            hook_max_sessions: env_usize(
                "TASKPACIFIST_HOOK_MAX_SESSIONS",
                defaults.hook_max_sessions,
            ),
            audit_max_entries: env_usize(
                "TASKPACIFIST_AUDIT_MAX_ENTRIES",
                defaults.audit_max_entries,
            ),
            request_timeout_ms: env_u64(
                "TASKPACIFIST_REQUEST_TIMEOUT_MS",
                defaults.request_timeout_ms,
            ),
            shutdown_timeout_secs: env_u64(
                "TASKPACIFIST_SHUTDOWN_TIMEOUT_SECS",
                defaults.shutdown_timeout_secs,
            ),
            cors_origin: std::env::var("TASKPACIFIST_CORS_ORIGIN")
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty()),
        }
    }

    pub fn body_limit_for(&self, path: &str) -> usize {
        if path == "/api/v1/import" {
            self.max_import_bytes
        } else if path == "/api/v1/tasks" || path.starts_with("/api/v1/tasks/") {
            self.max_task_bytes
        } else if path == "/api/v1/config" {
            self.max_config_bytes
        } else {
            self.max_query_bytes
        }
    }
}

#[derive(Default)]
pub struct Metrics {
    pub requests_total: AtomicU64,
    pub client_errors_total: AtomicU64,
    pub server_errors_total: AtomicU64,
    pub rate_limited_total: AtomicU64,
    pub mutations_total: AtomicU64,
    pub in_flight: AtomicI64,
    pub latency_us_total: AtomicU64,
    pub latency_us_max: AtomicU64,
}

pub struct MetricsSnapshot {
    pub requests_total: u64,
    pub client_errors_total: u64,
    pub server_errors_total: u64,
    pub rate_limited_total: u64,
    pub mutations_total: u64,
    pub in_flight: u64,
    pub latency_ms_avg: f64,
    pub latency_ms_max: f64,
}

pub struct InFlightGuard {
    metrics: Arc<Metrics>,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.metrics.in_flight.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Metrics {
    pub fn snapshot(&self) -> MetricsSnapshot {
        let requests_total = self.requests_total.load(Ordering::Relaxed);
        let latency_us_total = self.latency_us_total.load(Ordering::Relaxed);
        let latency_us_max = self.latency_us_max.load(Ordering::Relaxed);
        let in_flight = self.in_flight.load(Ordering::Relaxed).max(0) as u64;
        MetricsSnapshot {
            requests_total,
            client_errors_total: self.client_errors_total.load(Ordering::Relaxed),
            server_errors_total: self.server_errors_total.load(Ordering::Relaxed),
            rate_limited_total: self.rate_limited_total.load(Ordering::Relaxed),
            mutations_total: self.mutations_total.load(Ordering::Relaxed),
            in_flight,
            latency_ms_avg: if requests_total == 0 {
                0.0
            } else {
                latency_us_total as f64 / requests_total as f64 / 1000.0
            },
            latency_ms_max: latency_us_max as f64 / 1000.0,
        }
    }

    pub fn track_in_flight(self: &Arc<Self>) -> InFlightGuard {
        self.in_flight.fetch_add(1, Ordering::Relaxed);
        InFlightGuard {
            metrics: Arc::clone(self),
        }
    }

    pub fn record_response(&self, status: u16, latency_us: u64) {
        self.requests_total.fetch_add(1, Ordering::Relaxed);
        self.latency_us_total
            .fetch_add(latency_us, Ordering::Relaxed);
        self.latency_us_max.fetch_max(latency_us, Ordering::Relaxed);
        if (400..500).contains(&status) {
            self.client_errors_total.fetch_add(1, Ordering::Relaxed);
        } else if status >= 500 {
            self.server_errors_total.fetch_add(1, Ordering::Relaxed);
        }
    }
}

struct Bucket {
    tokens: f64,
    last_refill: Instant,
}

pub enum RateDecision {
    Allowed { remaining: u64, limit: u64 },
    Denied { retry_after_secs: u64, limit: u64 },
}

pub struct RateLimiter {
    rps: f64,
    burst: f64,
    buckets: Mutex<HashMap<String, Bucket>>,
}

impl RateLimiter {
    pub fn new(rps: f64, burst: f64) -> Self {
        let rps = if rps.is_finite() && rps > 0.0 {
            rps
        } else {
            0.0
        };
        let burst = if burst.is_finite() && burst > 0.0 {
            burst
        } else {
            rps.max(1.0)
        };
        Self {
            rps,
            burst,
            buckets: Mutex::new(HashMap::new()),
        }
    }

    pub fn enabled(&self) -> bool {
        self.rps > 0.0
    }

    pub fn limit(&self) -> u64 {
        self.burst.ceil().max(1.0) as u64
    }

    pub fn check(&self, key: &str) -> RateDecision {
        let limit = self.limit();
        if !self.enabled() {
            return RateDecision::Allowed {
                remaining: limit,
                limit,
            };
        }
        let now = Instant::now();
        let mut buckets = self
            .buckets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if buckets.len() > 10_000 && !buckets.contains_key(key) {
            let stale: Vec<String> = buckets
                .iter()
                .filter(|(_, bucket)| now.duration_since(bucket.last_refill).as_secs_f64() > 60.0)
                .map(|(k, _)| k.clone())
                .collect();
            for stale_key in stale {
                buckets.remove(&stale_key);
            }
        }
        let bucket = buckets.entry(key.to_string()).or_insert_with(|| Bucket {
            tokens: self.burst,
            last_refill: now,
        });
        let elapsed = now.duration_since(bucket.last_refill).as_secs_f64();
        bucket.tokens = (bucket.tokens + elapsed * self.rps).min(self.burst);
        bucket.last_refill = now;
        if bucket.tokens >= 1.0 {
            bucket.tokens -= 1.0;
            RateDecision::Allowed {
                remaining: bucket.tokens.floor().max(0.0) as u64,
                limit,
            }
        } else {
            let needed = 1.0 - bucket.tokens;
            let retry_after_secs = (needed / self.rps).ceil().max(1.0) as u64;
            RateDecision::Denied {
                retry_after_secs,
                limit,
            }
        }
    }
}
