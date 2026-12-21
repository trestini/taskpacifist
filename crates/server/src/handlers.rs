use std::collections::{BTreeMap, HashSet};

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Path, RawQuery, Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{any, delete, get, post, put},
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use taskpacifist_api::{
    ActionError, ActiveContext, AuditEntry, AuditLogResponse, BurndownPoint, BurndownResponse,
    CalendarDay, CalendarResponse, Capabilities, Config, ConfigPatch, Context, ContextDefinition,
    ContextsResponse, CountResult, ExportQuery, Filter as ApiFilter, HealthResponse, HistoryBucket,
    HistoryMonth, HistoryResponse, ImportResult, Info, MetricsResponse, Operation,
    ProjectsResponse, ReportsResponse, StatsResponse, SummaryBucket, SummaryResponse, TagsResponse,
    Task, TaskActionRequest, TaskActionResult, TaskCreate, TaskModification, TaskMutationResult,
    TaskQuery, TimesheetDay, TimesheetEntry, TimesheetResponse, UndoRequest, UndoResult, UndoStack,
    UserInfo,
};
use taskpacifist_core::{
    Annotation as DomainAnnotation, Computed, Task as DomainTask, TaskStatus, TimeContext,
    UrgencyConfig, compute_all_with_config, eval_filter_with_case, format_utc, parse_datetime,
    parse_filter, update_recurrence_mask,
};
use turso::Connection;
use uuid::Uuid;

use crate::config::{
    ConfigSnapshot, RecurrenceConfirmation, apply_overrides, load_effective_config,
    parse_rc_overrides, patch_config as patch_config_db, recurrence_settings,
    search_case_sensitive, urgency_config,
};
use crate::db;
use crate::error::ApiError;
use crate::hooks::{self, Hooks};
use crate::query;
use crate::state::config_timezone;

pub fn app(state: crate::state::AppState) -> Router {
    let api = Router::new()
        .route("/info", get(get_info))
        .route("/config", get(get_config).patch(patch_config_handler))
        .route("/tasks", any(tasks_collection))
        .route("/tasks/actions", post(apply_task_action))
        .route(
            "/tasks/{id}",
            get(get_task).patch(patch_task).delete(delete_task),
        )
        .route("/tasks/{id}/complete", post(complete_task))
        .route("/tasks/{id}/start", post(start_task))
        .route("/tasks/{id}/stop", post(stop_task))
        .route("/tasks/{id}/duplicate", post(duplicate_task))
        .route("/tasks/{id}/purge", post(purge_task))
        .route("/tasks/{id}/annotations", post(add_annotation))
        .route("/tasks/{id}/annotations/{index}", delete(remove_annotation))
        .route("/count", any(count_collection))
        .route("/export", any(export_collection))
        .route("/import", post(import_tasks))
        .route("/undo", get(list_undo).post(perform_undo))
        .route("/stats", get(get_stats))
        .route("/summary", get(get_summary))
        .route("/history", get(get_history))
        .route("/timesheet", get(get_timesheet))
        .route("/calendar", get(get_calendar))
        .route("/burndown", get(get_burndown))
        .route("/projects", get(list_projects))
        .route("/tags", get(list_tags))
        .route("/reports", get(list_reports_handler))
        .route("/contexts", get(list_contexts_handler))
        .route(
            "/contexts/active",
            get(get_active_context_handler).put(set_active_context_handler),
        )
        .route(
            "/contexts/{name}",
            put(put_context_handler).delete(delete_context_handler),
        )
        .route("/hooks/launch", post(hooks_launch))
        .route("/hooks/exit", post(hooks_exit))
        .route("/audit", get(list_audit_handler))
        .route("/metrics", get(get_metrics_handler));
    let api = api.layer(middleware::from_fn_with_state(
        state.clone(),
        idempotency_middleware,
    ));
    Router::new()
        .route("/health", get(health_handler))
        .nest("/api/v1", api)
        .with_state(state.clone())
        .layer(middleware::from_fn(hook_feedback_middleware))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            rate_limit_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            body_limit_middleware,
        ))
        .layer(DefaultBodyLimit::max(state.hardening.max_body_bytes))
        .layer(middleware::from_fn_with_state(
            state,
            observability_middleware,
        ))
}

fn new_request_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("req-{}-{nanos}-{counter}", std::process::id())
}

async fn body_limit_middleware(
    State(state): State<crate::state::AppState>,
    request: Request,
    next: Next,
) -> Response {
    let method = request.method().clone();
    let path = request.uri().path().to_string();
    let limit = state.hardening.body_limit_for(&path);
    if let Some(declared) = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<usize>().ok())
        && declared > limit
    {
        return ApiError::payload_too_large(limit).into_response();
    }
    if matches!(method.as_str(), "POST" | "PATCH" | "PUT" | "QUERY") {
        let (parts, body) = request.into_parts();
        let bytes = match axum::body::to_bytes(body, limit).await {
            Ok(bytes) => bytes,
            Err(_) => return ApiError::payload_too_large(limit).into_response(),
        };
        let request = Request::from_parts(parts, Body::from(bytes));
        next.run(request).await
    } else {
        next.run(request).await
    }
}

async fn rate_limit_middleware(
    State(state): State<crate::state::AppState>,
    request: Request,
    next: Next,
) -> Response {
    if request.uri().path() == "/health" {
        return next.run(request).await;
    }
    let key = state
        .authenticate(request.headers())
        .unwrap_or_else(|_| "anonymous".to_string());
    match state.rate_limiter.check(&key) {
        crate::hardening::RateDecision::Denied {
            retry_after_secs,
            limit,
        } => {
            state
                .metrics
                .rate_limited_total
                .fetch_add(1, Ordering::Relaxed);
            ApiError::rate_limited(retry_after_secs, limit).into_response()
        }
        crate::hardening::RateDecision::Allowed { remaining, limit } => {
            let mut response = next.run(request).await;
            if let Ok(value) = header::HeaderValue::from_str(&limit.to_string()) {
                response.headers_mut().insert("x-ratelimit-limit", value);
            }
            if let Ok(value) = header::HeaderValue::from_str(&remaining.to_string()) {
                response
                    .headers_mut()
                    .insert("x-ratelimit-remaining", value);
            }
            response
        }
    }
}

async fn observability_middleware(
    State(state): State<crate::state::AppState>,
    request: Request,
    next: Next,
) -> Response {
    let started = Instant::now();
    let method = request.method().as_str().to_string();
    let path = request.uri().path().to_string();
    let request_id = request
        .headers()
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| {
            !value.is_empty()
                && value.len() <= 128
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
        })
        .map(str::to_string)
        .unwrap_or_else(new_request_id);
    let auth_profile = state.authenticate(request.headers()).ok();
    if matches!(method.as_str(), "POST" | "PATCH" | "PUT" | "DELETE") {
        state
            .metrics
            .mutations_total
            .fetch_add(1, Ordering::Relaxed);
    }
    let timeout_ms = state.hardening.request_timeout_ms;
    let mut response = if timeout_ms == 0 {
        let _in_flight = state.metrics.track_in_flight();
        next.run(request).await
    } else {
        let metrics = state.metrics.clone();
        let next_future = next.run(request);
        let mut task = tokio::spawn(async move {
            let _in_flight = metrics.track_in_flight();
            next_future.await
        });
        match tokio::time::timeout(std::time::Duration::from_millis(timeout_ms), &mut task).await {
            Ok(Ok(response)) => response,
            Ok(Err(err)) => {
                tracing::error!(error = ?err, request_id = %request_id, "request task failed");
                ApiError::internal("request task failed").into_response()
            }
            Err(_) => {
                tracing::warn!(
                    request_id = %request_id,
                    method = %method,
                    path = %path,
                    timeout_ms,
                    "request timed out"
                );
                ApiError::gateway_timeout(timeout_ms).into_response()
            }
        }
    };
    let status = response.status().as_u16();
    let latency_us = started.elapsed().as_micros().min(u64::MAX as u128) as u64;
    let latency_ms = latency_us as f64 / 1000.0;
    if let Ok(value) = header::HeaderValue::from_str(&request_id) {
        response.headers_mut().insert("x-request-id", value);
    }
    state.metrics.record_response(status, latency_us);
    let profile_label = auth_profile.as_deref().unwrap_or("anonymous");
    if status >= 500 {
        tracing::error!(
            target: "http",
            request_id = %request_id,
            method = %method,
            path = %path,
            status,
            latency_ms,
            profile = %profile_label,
            "request completed"
        );
    } else if status >= 400 {
        tracing::warn!(
            target: "http",
            request_id = %request_id,
            method = %method,
            path = %path,
            status,
            latency_ms,
            profile = %profile_label,
            "request completed"
        );
    } else {
        tracing::info!(
            target: "http",
            request_id = %request_id,
            method = %method,
            path = %path,
            status,
            latency_ms,
            profile = %profile_label,
            "request completed"
        );
    }

    let is_mutation = matches!(method.as_str(), "POST" | "PATCH" | "PUT" | "DELETE");
    let idempotent_replay = response.headers().contains_key("idempotent-replayed");
    if state.hardening.audit_enabled
        && is_mutation
        && !path.starts_with("/api/v1/hooks/")
        && !idempotent_replay
        && let Some(profile) = auth_profile
    {
        let timestamp = taskpacifist_core::format_utc(chrono::Utc::now());
        let max_entries = state.hardening.audit_max_entries;
        match state.db.try_lock() {
            Ok(guard) => {
                if let Err(err) = db::record_audit(
                    &guard,
                    &profile,
                    &timestamp,
                    &request_id,
                    &method,
                    &path,
                    status,
                    max_entries,
                )
                .await
                {
                    tracing::error!(error = ?err, "failed to write audit log entry");
                }
            }
            Err(_) => {
                let state = state.clone();
                tokio::spawn(async move {
                    let _in_flight = state.metrics.track_in_flight();
                    let guard = state.db.lock().await;
                    if let Err(err) = db::record_audit(
                        &guard,
                        &profile,
                        &timestamp,
                        &request_id,
                        &method,
                        &path,
                        status,
                        max_entries,
                    )
                    .await
                    {
                        tracing::error!(error = ?err, "failed to write audit log entry");
                    }
                });
            }
        }
    }
    response
}

async fn health_handler(State(state): State<crate::state::AppState>) -> Result<Response, ApiError> {
    let guard = state.db.lock().await;
    if let Err(err) = guard.query("SELECT 1", Vec::<turso::Value>::new()).await {
        tracing::error!(error = ?err, "health check database query failed");
        return Err(ApiError::service_unavailable("database unavailable"));
    }
    drop(guard);
    let body = HealthResponse {
        status: "ok".to_string(),
        version: state.server_version.clone(),
        uptime_seconds: state.started_at.elapsed().as_secs(),
    };
    Ok(json_response(StatusCode::OK, &body, None))
}

async fn get_metrics_handler(
    State(state): State<crate::state::AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let _profile = state.authenticate(&headers)?;
    let snapshot = state.metrics.snapshot();
    let body = MetricsResponse {
        uptime_seconds: state.started_at.elapsed().as_secs(),
        requests_total: snapshot.requests_total,
        client_errors_total: snapshot.client_errors_total,
        server_errors_total: snapshot.server_errors_total,
        rate_limited_total: snapshot.rate_limited_total,
        mutations_total: snapshot.mutations_total,
        in_flight: snapshot.in_flight,
        latency_ms_avg: snapshot.latency_ms_avg,
        latency_ms_max: snapshot.latency_ms_max,
    };
    Ok(json_response(StatusCode::OK, &body, None))
}

async fn list_audit_handler(
    State(state): State<crate::state::AppState>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    let profile = state.authenticate(&headers)?;
    let pairs = query_pairs(raw)?;
    let limit = match param(&pairs, "limit") {
        Some(value) => value
            .parse::<u32>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| {
                ApiError::validation_field(
                    "limit",
                    "invalid_limit",
                    "limit must be a positive integer",
                )
            })?
            .min(1000) as i64,
        None => 100,
    };
    let offset = match param(&pairs, "offset") {
        Some(value) => value.parse::<u32>().ok().ok_or_else(|| {
            ApiError::validation_field(
                "offset",
                "invalid_offset",
                "offset must be a non-negative integer",
            )
        })? as i64,
        None => 0,
    };
    let method = match param(&pairs, "method") {
        Some(value) if !value.trim().is_empty() => Some(value.trim().to_ascii_uppercase()),
        _ => None,
    };
    let path = param(&pairs, "path")
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let request_id = param(&pairs, "request_id")
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let status = match param(&pairs, "status") {
        Some(value) => Some(
            value
                .parse::<u16>()
                .ok()
                .filter(|code| (100..=599).contains(code))
                .ok_or_else(|| {
                    ApiError::validation_field(
                        "status",
                        "invalid_status",
                        "status must be an HTTP status code between 100 and 599",
                    )
                })?,
        ),
        None => None,
    };
    let since = parse_audit_time(&pairs, "since")?;
    let until = parse_audit_time(&pairs, "until")?;
    let filter = db::AuditFilter {
        limit,
        offset,
        method,
        path,
        status,
        request_id,
        since,
        until,
    };
    let guard = state.db.lock().await;
    let (entries, total) = db::list_audit(&guard, &profile, &filter).await?;
    let response = AuditLogResponse {
        total,
        entries: entries
            .into_iter()
            .map(|entry| AuditEntry {
                id: entry.id,
                timestamp: entry.timestamp,
                request_id: entry.request_id,
                method: entry.method,
                path: entry.path,
                status: entry.status,
            })
            .collect(),
    };
    Ok(json_response(StatusCode::OK, &response, None))
}

fn parse_audit_time(pairs: &[(String, String)], field: &str) -> Result<Option<String>, ApiError> {
    let Some(value) = param(pairs, field).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let parsed = chrono::DateTime::parse_from_rfc3339(value).map_err(|_| {
        ApiError::validation_field(
            field,
            "invalid_timestamp",
            format!("{field} must be an RFC 3339 timestamp"),
        )
    })?;
    Ok(Some(taskpacifist_core::format_utc(
        parsed.with_timezone(&chrono::Utc),
    )))
}

async fn hook_feedback_middleware(request: Request, next: Next) -> Response {
    let (mut response, feedback) = hooks::collect_feedback(next.run(request)).await;
    for line in feedback {
        if let Ok(value) = header::HeaderValue::from_str(&hooks::percent_encode(&line)) {
            response.headers_mut().append(hooks::FEEDBACK_HEADER, value);
        }
    }
    response
}

async fn hooks_launch(
    State(state): State<crate::state::AppState>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    let _profile = state.authenticate(&headers)?;
    let pairs = query_pairs(raw)?;
    let rc_pairs = parse_rc_overrides(&pairs);
    let guard = state.db.lock().await;
    let conn: &Connection = &guard;
    let mut snapshot = load_effective_config(conn, &_profile).await?;
    apply_overrides(&mut snapshot.values, &rc_pairs);
    let session_id = headers
        .get(hooks::SESSION_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(hooks::percent_decode);
    if let Some(session_id) = session_id.clone() {
        let mut sessions = state.hook_sessions.lock().await;
        hooks::prune_hook_sessions(
            &mut sessions,
            state.hardening.hook_session_ttl_secs,
            state.hardening.hook_max_sessions,
        );
        sessions.insert(session_id, hooks::HookSession::new());
    }
    let hook_engine = Hooks::from_request(&state, &headers, &snapshot.values, "launch");
    if let Err(err) = hook_engine.on_launch().await {
        if let Some(session_id) = session_id {
            state.hook_sessions.lock().await.remove(&session_id);
        }
        return Err(err.into());
    }
    Ok(empty_response(StatusCode::NO_CONTENT, &[]))
}

async fn hooks_exit(
    State(state): State<crate::state::AppState>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    let profile = state.authenticate(&headers)?;
    let pairs = query_pairs(raw)?;
    let rc_pairs = parse_rc_overrides(&pairs);
    let guard = state.db.lock().await;
    let conn: &Connection = &guard;
    let mut snapshot = load_effective_config(conn, &profile).await?;
    apply_overrides(&mut snapshot.values, &rc_pairs);
    let session_id = headers
        .get(hooks::SESSION_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(hooks::percent_decode);
    let Some(session_id) = session_id else {
        return Ok(empty_response(StatusCode::NO_CONTENT, &[]));
    };
    let session = {
        let mut sessions = state.hook_sessions.lock().await;
        hooks::prune_hook_sessions(
            &mut sessions,
            state.hardening.hook_session_ttl_secs,
            state.hardening.hook_max_sessions,
        );
        sessions.remove(&session_id)
    };
    let Some(session) = session else {
        return Ok(empty_response(StatusCode::NO_CONTENT, &[]));
    };
    if session.aborted {
        return Ok(empty_response(StatusCode::NO_CONTENT, &[]));
    }
    let hook_engine = Hooks::from_request(&state, &headers, &snapshot.values, "exit");
    let changed: Vec<DomainTask> = session.changes.values().cloned().collect();
    hook_engine.on_exit(&changed).await?;
    Ok(empty_response(StatusCode::NO_CONTENT, &[]))
}

fn default_computed() -> Computed {
    Computed {
        urgency: 0.0,
        virtual_tags: Vec::new(),
        is_blocked: false,
        is_blocking: false,
        is_ready: false,
    }
}

fn decode_query_component(raw: &str) -> Result<String, ApiError> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                if i + 2 >= bytes.len() {
                    return Err(ApiError::bad_request(
                        "invalid query string: truncated escape",
                    ));
                }
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3])
                    .map_err(|_| ApiError::bad_request("invalid query string: invalid escape"))?;
                let byte = u8::from_str_radix(hex, 16)
                    .map_err(|_| ApiError::bad_request("invalid query string: invalid escape"))?;
                out.push(byte);
                i += 3;
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| ApiError::bad_request("invalid query string: invalid UTF-8"))
}

fn query_pairs(raw: Option<String>) -> Result<Vec<(String, String)>, ApiError> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    let mut pairs = Vec::new();
    for segment in raw.split('&').filter(|s| !s.is_empty()) {
        let (key, value) = segment.split_once('=').unwrap_or((segment, ""));
        pairs.push((decode_query_component(key)?, decode_query_component(value)?));
    }
    Ok(pairs)
}

fn param<'a>(pairs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    pairs
        .iter()
        .rev()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

fn parse_json<T: DeserializeOwned>(body: &[u8]) -> Result<T, ApiError> {
    if body.is_empty() {
        return Err(ApiError::bad_request("request body must contain JSON"));
    }
    serde_json::from_slice::<T>(body).map_err(|e| match e.classify() {
        serde_json::error::Category::Syntax | serde_json::error::Category::Eof => {
            ApiError::bad_request(format!("invalid JSON body: {e}"))
        }
        serde_json::error::Category::Data | serde_json::error::Category::Io => {
            ApiError::validation_field("body", "invalid_request", e.to_string())
        }
    })
}

fn json_response<T: Serialize>(status: StatusCode, body: &T, etag: Option<&str>) -> Response {
    let mut response = (status, Json(body)).into_response();
    if let Some(etag) = etag {
        if let Ok(value) = header::HeaderValue::from_str(etag) {
            response.headers_mut().insert(header::ETAG, value);
        }
    }
    response
}

fn empty_response(status: StatusCode, headers: &[(&str, &str)]) -> Response {
    let mut response = status.into_response();
    for (name, value) in headers {
        if let Ok(value) = header::HeaderValue::from_str(value) {
            response.headers_mut().insert(
                header::HeaderName::from_bytes(name.as_bytes()).expect("valid header"),
                value,
            );
        }
    }
    response
}

fn task_etag(task: &DomainTask) -> String {
    format!("\"{}-{}\"", task.uuid, task.revision)
}

fn check_if_match(headers: &HeaderMap, etag: &str, required: bool) -> Result<(), ApiError> {
    let header = headers
        .get(header::IF_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| !v.is_empty());
    match header {
        None if required => Err(ApiError::precondition_required(
            "If-Match header is required for this mutation",
        )),
        None => Ok(()),
        Some("*") => Ok(()),
        Some(value) if value == etag => Ok(()),
        Some(_) => Err(ApiError::precondition_failed(
            "task revision does not match If-Match",
        )),
    }
}

fn if_none_match_matches(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(|v| {
            v.split(',')
                .map(str::trim)
                .any(|candidate| candidate == "*" || candidate == etag)
        })
        .unwrap_or(false)
}

fn parse_date_value(
    field: &str,
    value: Option<&str>,
    ctx: &TimeContext,
) -> Result<Option<String>, ApiError> {
    match value {
        None => Ok(None),
        Some(raw) => {
            let dt = parse_datetime(raw, ctx)
                .map_err(|e| ApiError::validation_field(field, "invalid_date", e))?;
            Ok(Some(format_utc(dt)))
        }
    }
}

fn validate_priority(priority: &str) -> Result<(), ApiError> {
    if matches!(priority, "H" | "M" | "L") {
        Ok(())
    } else {
        Err(ApiError::validation_field(
            "priority",
            "invalid_priority",
            format!("The 'priority' attribute does not allow a value of '{priority}'."),
        ))
    }
}

fn normalize_tags(tags: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for tag in tags {
        let t = tag.trim();
        if !t.is_empty() && !out.iter().any(|x| x == t) {
            out.push(t.to_string());
        }
    }
    out
}

async fn load_config_and_ctx(
    state: &crate::state::AppState,
    conn: &Connection,
    headers: &HeaderMap,
    profile: &str,
    rc_pairs: &[(String, String)],
) -> Result<(ConfigSnapshot, TimeContext), ApiError> {
    let mut snapshot = load_effective_config(conn, profile).await?;
    apply_overrides(&mut snapshot.values, rc_pairs);
    let ctx = state.time_context(headers, config_timezone(&snapshot.values))?;
    Ok((snapshot, ctx))
}

async fn api_task_after_write(
    conn: &Connection,
    profile: &str,
    uuid: Uuid,
    ctx: &TimeContext,
    urgency: &UrgencyConfig,
) -> Result<Task, ApiError> {
    let all = db::load_tasks(conn, profile).await?;
    let computed = compute_all_with_config(&all, ctx, urgency);
    let task = all
        .iter()
        .find(|t| t.uuid == uuid)
        .ok_or_else(|| ApiError::internal("task disappeared after write"))?;
    let c = computed
        .get(&uuid)
        .cloned()
        .unwrap_or_else(default_computed);
    Ok(Task::from_domain(task, &c))
}

async fn api_tasks_for_uuids(
    conn: &Connection,
    profile: &str,
    uuids: &[Uuid],
    ctx: &TimeContext,
    urgency: &UrgencyConfig,
) -> Result<Vec<Task>, ApiError> {
    let all = db::load_tasks(conn, profile).await?;
    let computed = compute_all_with_config(&all, ctx, urgency);
    let mut out = Vec::new();
    for uuid in uuids {
        if let Some(task) = all.iter().find(|t| t.uuid == *uuid) {
            let c = computed.get(uuid).cloned().unwrap_or_else(default_computed);
            out.push(Task::from_domain(task, &c));
        }
    }
    Ok(out)
}

fn duplicate_domain(source: &DomainTask, id: i64, now: &str) -> DomainTask {
    let is_template = source.status == TaskStatus::Recurring;
    let is_child = source.parent.is_some();
    DomainTask {
        uuid: Uuid::new_v4(),
        id,
        description: source.description.clone(),
        status: if is_template {
            TaskStatus::Recurring
        } else {
            TaskStatus::Pending
        },
        project: source.project.clone(),
        priority: source.priority.clone(),
        due: source.due.clone(),
        scheduled: source.scheduled.clone(),
        wait: source.wait.clone(),
        until: if is_child { None } else { source.until.clone() },
        entry: now.to_string(),
        modified: now.to_string(),
        start: None,
        end: None,
        recur: if is_child { None } else { source.recur.clone() },
        rtype: source.rtype.clone(),
        mask: None,
        imask: None,
        parent: None,
        tags: source.tags.clone(),
        annotations: source.annotations.clone(),
        depends: source.depends.clone(),
        udas: source.udas.clone(),
        revision: 1,
    }
}

async fn update_parent_mask(
    conn: &Connection,
    profile: &str,
    all: &mut [DomainTask],
    child: &DomainTask,
    now: &str,
    hooks: &Hooks,
) -> Result<Option<(DomainTask, DomainTask)>, ApiError> {
    let Some(parent_uuid) = child.parent else {
        return Ok(None);
    };
    let Some(idx) = all.iter().position(|t| t.uuid == parent_uuid) else {
        return Ok(None);
    };
    let old_parent = all[idx].clone();
    let mut parent = old_parent.clone();
    if !update_recurrence_mask(child, &mut parent) {
        return Ok(None);
    }
    parent.modified = now.to_string();
    parent.revision += 1;
    hooks.on_modify(&old_parent, &mut parent).await?;
    db::update_task(conn, profile, &parent).await?;
    all[idx] = parent.clone();
    Ok(Some((old_parent, parent)))
}

fn push_unique_snapshot(snapshots: &mut Vec<DomainTask>, task: DomainTask) {
    if !snapshots.iter().any(|t| t.uuid == task.uuid) {
        snapshots.push(task);
    }
}

async fn record_undo(
    conn: &Connection,
    profile: &str,
    command: &str,
    ctx: &TimeContext,
    snapshots: &[DomainTask],
    created: &[Uuid],
) -> Result<(), ApiError> {
    db::record_operation(
        conn,
        profile,
        command,
        &format_utc(ctx.now),
        snapshots,
        created,
    )
    .await
}

async fn get_info(
    State(state): State<crate::state::AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let profile = state.authenticate(&headers)?;
    let guard = state.db.lock().await;
    let snapshot = load_effective_config(&guard, &profile).await?;
    let ctx = state.time_context(&headers, config_timezone(&snapshot.values))?;
    let info = Info {
        server_version: state.server_version.clone(),
        api_version: "1.0".into(),
        taskwarrior_compatibility: "3.x core subset".into(),
        user: UserInfo {
            id: profile,
            name: None,
        },
        time_zone: ctx.tz.name().to_string(),
        capabilities: Capabilities {
            query_methods: vec!["GET".into(), "QUERY".into()],
            filter_expressions: true,
            recurrence: true,
            undo: true,
            import_export: true,
            contexts: true,
            sync: false,
            analytics: true,
        },
    };
    Ok(json_response(StatusCode::OK, &info, None))
}

async fn get_config(
    State(state): State<crate::state::AppState>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    let profile = state.authenticate(&headers)?;
    let pairs = query_pairs(raw)?;
    let rc_pairs = parse_rc_overrides(&pairs);
    let guard = state.db.lock().await;
    let snapshot = load_effective_config(&guard, &profile).await?;
    let mut values = snapshot.values;
    apply_overrides(&mut values, &rc_pairs);
    let config = Config {
        revision: snapshot.revision,
        values,
        updated_at: snapshot.updated_at,
    };
    let etag = format!("\"config-{}\"", snapshot.revision);
    Ok(json_response(StatusCode::OK, &config, Some(&etag)))
}

async fn patch_config_handler(
    State(state): State<crate::state::AppState>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let profile = state.authenticate(&headers)?;
    let pairs = query_pairs(raw)?;
    let rc_pairs = parse_rc_overrides(&pairs);
    let patch: ConfigPatch = parse_json(&body)?;
    let guard = state.db.lock().await;
    let before = load_effective_config(&guard, &profile).await?;
    let etag = format!("\"config-{}\"", before.revision);
    check_if_match(&headers, &etag, false)?;
    let now = format_utc(chrono::Utc::now());
    let set = patch.set.unwrap_or_default();
    let unset = patch.unset.unwrap_or_default();
    if set.is_empty() && unset.is_empty() {
        return Err(ApiError::validation_field(
            "body",
            "empty_patch",
            "config patch must set or unset at least one key",
        ));
    }
    patch_config_db(&guard, &profile, &set, &unset, &now).await?;
    let snapshot = load_effective_config(&guard, &profile).await?;
    let mut values = snapshot.values;
    apply_overrides(&mut values, &rc_pairs);
    let config = Config {
        revision: snapshot.revision,
        values,
        updated_at: snapshot.updated_at,
    };
    let etag = format!("\"config-{}\"", snapshot.revision);
    Ok(json_response(StatusCode::OK, &config, Some(&etag)))
}

fn has_accept(headers: &HeaderMap, needle: &str) -> bool {
    headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.to_ascii_lowercase().contains(needle))
        .unwrap_or(false)
}

async fn tasks_collection(
    State(state): State<crate::state::AppState>,
    method: Method,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let pairs = query_pairs(raw)?;
    let rc_pairs = parse_rc_overrides(&pairs);
    match method.as_str() {
        "OPTIONS" => Ok(empty_response(
            StatusCode::NO_CONTENT,
            &[
                ("allow", "GET, QUERY, POST, OPTIONS"),
                ("accept-query", "application/json"),
            ],
        )),
        "GET" => {
            let profile = state.authenticate(&headers)?;
            let limit = match param(&pairs, "limit") {
                Some(v) => Some(v.parse::<u32>().map_err(|_| {
                    ApiError::validation_field(
                        "limit",
                        "invalid_limit",
                        "limit must be a non-negative integer",
                    )
                })?),
                None => None,
            };
            let query = TaskQuery {
                filter: param(&pairs, "filter")
                    .map(|f| taskpacifist_api::Filter::Raw(f.to_string())),
                report: param(&pairs, "report").map(str::to_string),
                context: param(&pairs, "context").map(str::to_string),
                sort: param(&pairs, "sort").map(str::to_string),
                limit,
                cursor: param(&pairs, "cursor").map(str::to_string),
            };
            let guard = state.db.lock().await;
            let result =
                query::run_task_query(&state, &guard, &headers, &profile, &query, &rc_pairs)
                    .await?;
            let mut response = json_response(StatusCode::OK, &result, None);
            if let Some(cursor) = &result.next_cursor {
                let limit = query.limit.unwrap_or(query::DEFAULT_LIMIT);
                let link = format!("</api/v1/tasks?cursor={cursor}&limit={limit}>; rel=\"next\"");
                if let Ok(value) = header::HeaderValue::from_str(&link) {
                    response.headers_mut().insert(header::LINK, value);
                }
            }
            Ok(response)
        }
        "QUERY" => {
            let profile = state.authenticate(&headers)?;
            let query: TaskQuery = parse_json(&body)?;
            let guard = state.db.lock().await;
            let result =
                query::run_task_query(&state, &guard, &headers, &profile, &query, &rc_pairs)
                    .await?;
            Ok(json_response(StatusCode::OK, &result, None))
        }
        "POST" => {
            let profile = state.authenticate(&headers)?;
            let request: TaskCreate = parse_json(&body)?;
            let guard = state.db.lock().await;
            let conn: &Connection = &guard;
            let (snapshot, ctx) =
                load_config_and_ctx(&state, conn, &headers, &profile, &rc_pairs).await?;
            let hook_engine = Hooks::from_request(&state, &headers, &snapshot.values, "add");

            if request.description.trim().is_empty() {
                return Err(ApiError::validation_field(
                    "description",
                    "required",
                    "description must not be empty",
                ));
            }
            if let Some(priority) = &request.priority {
                validate_priority(priority)?;
            }

            let due = parse_date_value("due", request.due.as_deref(), &ctx)?;
            let scheduled = parse_date_value("scheduled", request.scheduled.as_deref(), &ctx)?;
            let wait = parse_date_value("wait", request.wait.as_deref(), &ctx)?;
            let until = parse_date_value("until", request.until.as_deref(), &ctx)?;
            let recur = request.recur.clone().filter(|s| !s.trim().is_empty());
            if recur.is_some() && due.is_none() {
                return Err(ApiError::validation_field(
                    "recur",
                    "missing_due",
                    "a recurring task must also have a due date",
                ));
            }
            let mut rtype = request.rtype.clone().filter(|s| !s.trim().is_empty());
            if recur.is_some() && rtype.is_none() {
                rtype = Some("periodic".to_string());
            }
            if let Some(rt) = &rtype {
                if !matches!(rt.as_str(), "periodic" | "chained") {
                    return Err(ApiError::validation_field(
                        "rtype",
                        "invalid_rtype",
                        "rtype must be periodic or chained",
                    ));
                }
            }

            let mut annotations = Vec::new();
            for ann in request.annotations.unwrap_or_default() {
                if ann.description.trim().is_empty() {
                    return Err(ApiError::validation_field(
                        "annotations",
                        "invalid_annotation",
                        "annotation description must not be empty",
                    ));
                }
                let entry = match ann.entry.as_deref() {
                    Some(raw) => format_utc(parse_datetime(raw, &ctx).map_err(|e| {
                        ApiError::validation_field("annotations", "invalid_date", e)
                    })?),
                    None => format_utc(ctx.now),
                };
                annotations.push(DomainAnnotation {
                    entry,
                    description: ann.description,
                });
            }

            let tags = normalize_tags(&request.tags.unwrap_or_default());
            let now_string = format_utc(ctx.now);

            db::begin(conn).await?;
            let result: Result<DomainTask, ApiError> = async {
                let existing = db::load_tasks(conn, &profile).await?;
                let depends =
                    db::resolve_many_uuid(&existing, &request.depends.clone().unwrap_or_default())
                        .map_err(|e| {
                            ApiError::validation_field(
                                "depends",
                                "invalid_dependency",
                                e.detail.unwrap_or_default(),
                            )
                        })?;
                let id = db::allocate_task_id(conn, &profile).await?;
                let status = if recur.is_some() && due.is_some() {
                    TaskStatus::Recurring
                } else if wait
                    .as_deref()
                    .and_then(|w| chrono::DateTime::parse_from_rfc3339(w).ok())
                    .map(|w| w.with_timezone(&chrono::Utc) > ctx.now)
                    .unwrap_or(false)
                {
                    TaskStatus::Waiting
                } else {
                    TaskStatus::Pending
                };
                let mut task = DomainTask {
                    uuid: Uuid::new_v4(),
                    id,
                    description: request.description.trim().to_string(),
                    status,
                    project: request
                        .project
                        .clone()
                        .map(|p| p.trim().to_string())
                        .filter(|p| !p.is_empty()),
                    priority: request.priority.clone(),
                    due,
                    scheduled,
                    wait,
                    until,
                    entry: now_string.clone(),
                    modified: now_string.clone(),
                    start: None,
                    end: None,
                    recur,
                    rtype,
                    mask: None,
                    imask: None,
                    parent: None,
                    tags,
                    annotations,
                    depends,
                    udas: request.udas.clone().unwrap_or_default(),
                    revision: 1,
                };
                hook_engine.on_add(&mut task).await?;
                db::insert_task(conn, &profile, &task).await?;
                db::record_operation(conn, &profile, "add", &now_string, &[], &[task.uuid]).await?;
                Ok(task)
            }
            .await;

            let task = match result {
                Ok(task) => {
                    db::commit(conn).await?;
                    task
                }
                Err(err) => {
                    db::rollback(conn).await;
                    return Err(err);
                }
            };
            let api_task = api_task_after_write(
                conn,
                &profile,
                task.uuid,
                &ctx,
                &urgency_config(&snapshot.values),
            )
            .await?;
            let mut response =
                json_response(StatusCode::CREATED, &api_task, Some(&task_etag(&task)));
            if let Ok(location) =
                header::HeaderValue::from_str(&format!("/api/v1/tasks/{}", task.uuid))
            {
                response.headers_mut().insert(header::LOCATION, location);
            }
            Ok(response)
        }
        _ => Err(ApiError::method_not_allowed()),
    }
}

async fn get_task(
    State(state): State<crate::state::AppState>,
    Path(identifier): Path<String>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    let profile = state.authenticate(&headers)?;
    let pairs = query_pairs(raw)?;
    let rc_pairs = parse_rc_overrides(&pairs);
    let guard = state.db.lock().await;
    let conn: &Connection = &guard;
    let (snapshot, ctx) = load_config_and_ctx(&state, conn, &headers, &profile, &rc_pairs).await?;
    let mut all = db::load_tasks(conn, &profile).await?;
    taskpacifist_core::refresh_waiting(&mut all, ctx.now);
    let idx = db::resolve_identifier(&all, &identifier)?;
    let target = &all[idx];
    let etag = task_etag(target);
    if if_none_match_matches(&headers, &etag) {
        return Ok(empty_response(
            StatusCode::NOT_MODIFIED,
            &[("etag", etag.as_str())],
        ));
    }
    let urgency = urgency_config(&snapshot.values);
    let computed = compute_all_with_config(&all, &ctx, &urgency);
    let c = computed
        .get(&target.uuid)
        .cloned()
        .unwrap_or_else(default_computed);
    let api_task = Task::from_domain(target, &c);
    Ok(json_response(StatusCode::OK, &api_task, Some(&etag)))
}

fn reconcile_wait_status(task: &mut DomainTask, ctx: &TimeContext) -> Result<(), ApiError> {
    if !matches!(task.status, TaskStatus::Pending | TaskStatus::Waiting) {
        return Ok(());
    }
    let wait_dt = match task.wait.as_deref() {
        Some(raw) => Some(
            chrono::DateTime::parse_from_rfc3339(raw)
                .map(|d| d.with_timezone(&chrono::Utc))
                .map_err(|e| ApiError::internal(format!("invalid stored wait date: {e}")))?,
        ),
        None => None,
    };
    if wait_dt.map(|d| d > ctx.now).unwrap_or(false) {
        task.status = TaskStatus::Waiting;
    } else if task.status == TaskStatus::Waiting {
        task.status = TaskStatus::Pending;
    }
    Ok(())
}

fn apply_modification(
    task: &mut DomainTask,
    modification: &TaskModification,
    all_tasks: &[DomainTask],
    ctx: &TimeContext,
) -> Result<(), ApiError> {
    if let Some(set) = &modification.set {
        if let Some(description) = &set.description {
            match description {
                Some(d) if !d.trim().is_empty() => task.description = d.trim().to_string(),
                Some(_) => {
                    return Err(ApiError::validation_field(
                        "set.description",
                        "invalid_description",
                        "description must not be empty",
                    ));
                }
                None => {
                    return Err(ApiError::validation_field(
                        "set.description",
                        "required",
                        "description cannot be unset",
                    ));
                }
            }
        }
        if let Some(project) = &set.project {
            task.project = project
                .as_ref()
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty());
        }
        if let Some(priority) = &set.priority {
            if let Some(p) = priority {
                validate_priority(p)?;
                task.priority = Some(p.clone());
            } else {
                task.priority = None;
            }
        }
        if let Some(due) = &set.due {
            task.due = match due {
                Some(raw) => {
                    Some(format_utc(parse_datetime(raw, ctx).map_err(|e| {
                        ApiError::validation_field("set.due", "invalid_date", e)
                    })?))
                }
                None => None,
            };
        }
        if let Some(scheduled) = &set.scheduled {
            task.scheduled = match scheduled {
                Some(raw) => Some(format_utc(parse_datetime(raw, ctx).map_err(|e| {
                    ApiError::validation_field("set.scheduled", "invalid_date", e)
                })?)),
                None => None,
            };
        }
        if let Some(wait) = &set.wait {
            task.wait = match wait {
                Some(raw) => {
                    Some(format_utc(parse_datetime(raw, ctx).map_err(|e| {
                        ApiError::validation_field("set.wait", "invalid_date", e)
                    })?))
                }
                None => None,
            };
        }
        if let Some(until) = &set.until {
            task.until = match until {
                Some(raw) => Some(format_utc(parse_datetime(raw, ctx).map_err(|e| {
                    ApiError::validation_field("set.until", "invalid_date", e)
                })?)),
                None => None,
            };
        }
        if let Some(recur) = &set.recur {
            task.recur = recur.clone().filter(|s| !s.trim().is_empty());
        }
        if let Some(rtype) = &set.rtype {
            if let Some(rt) = rtype {
                if !matches!(rt.as_str(), "periodic" | "chained") {
                    return Err(ApiError::validation_field(
                        "set.rtype",
                        "invalid_rtype",
                        "rtype must be periodic or chained",
                    ));
                }
                task.rtype = Some(rt.clone());
            } else {
                task.rtype = None;
            }
        }
        if let Some(udas) = &set.udas {
            match udas {
                Some(map) => {
                    for (key, value) in map {
                        if value.is_null() {
                            task.udas.remove(key);
                        } else {
                            task.udas.insert(key.clone(), value.clone());
                        }
                    }
                }
                None => task.udas.clear(),
            }
        }
    }

    if let Some(unset) = &modification.unset {
        for name in unset {
            match name.to_ascii_lowercase().as_str() {
                "project" => task.project = None,
                "priority" => task.priority = None,
                "due" => task.due = None,
                "scheduled" => task.scheduled = None,
                "wait" => task.wait = None,
                "until" => task.until = None,
                "recur" => task.recur = None,
                "rtype" => task.rtype = None,
                "start" => task.start = None,
                other => {
                    return Err(ApiError::validation_field(
                        "unset",
                        "invalid_attribute",
                        format!("attribute '{other}' cannot be unset"),
                    ));
                }
            }
        }
    }

    if let Some(tags) = &modification.add_tags {
        for tag in normalize_tags(tags) {
            if !task.tags.iter().any(|t| t == &tag) {
                task.tags.push(tag);
            }
        }
    }
    if let Some(tags) = &modification.remove_tags {
        task.tags.retain(|t| !tags.iter().any(|x| x == t));
    }

    if let Some(depends) = &modification.add_depends {
        let resolved = db::resolve_many_uuid(all_tasks, depends).map_err(|e| {
            ApiError::validation_field(
                "addDepends",
                "invalid_dependency",
                e.detail.unwrap_or_default(),
            )
        })?;
        for uuid in resolved {
            if uuid == task.uuid {
                return Err(ApiError::validation_field(
                    "addDepends",
                    "self_dependency",
                    "a task cannot depend on itself",
                ));
            }
            if !task.depends.contains(&uuid) {
                task.depends.push(uuid);
            }
        }
    }
    if let Some(depends) = &modification.remove_depends {
        let resolved = db::resolve_many_uuid(all_tasks, depends).map_err(|e| {
            ApiError::validation_field(
                "removeDepends",
                "invalid_dependency",
                e.detail.unwrap_or_default(),
            )
        })?;
        task.depends.retain(|d| !resolved.contains(d));
    }

    if let Some(text) = &modification.append_description {
        if text.trim().is_empty() {
            return Err(ApiError::validation_field(
                "appendDescription",
                "invalid_description",
                "appended text must not be empty",
            ));
        }
        if task.description.is_empty() {
            task.description = text.trim().to_string();
        } else {
            task.description = format!("{} {}", task.description, text.trim());
        }
    }
    if let Some(text) = &modification.prepend_description {
        if text.trim().is_empty() {
            return Err(ApiError::validation_field(
                "prependDescription",
                "invalid_description",
                "prepended text must not be empty",
            ));
        }
        if task.description.is_empty() {
            task.description = text.trim().to_string();
        } else {
            task.description = format!("{} {}", text.trim(), task.description);
        }
    }

    if let Some(annotations) = &modification.add_annotations {
        for ann in annotations {
            if ann.description.trim().is_empty() {
                return Err(ApiError::validation_field(
                    "addAnnotations",
                    "invalid_annotation",
                    "annotation description must not be empty",
                ));
            }
            let entry = match ann.entry.as_deref() {
                Some(raw) => format_utc(parse_datetime(raw, ctx).map_err(|e| {
                    ApiError::validation_field("addAnnotations", "invalid_date", e)
                })?),
                None => format_utc(ctx.now),
            };
            task.annotations.push(DomainAnnotation {
                entry,
                description: ann.description.clone(),
            });
        }
    }
    if let Some(annotations) = &modification.remove_annotations {
        task.annotations.retain(|existing| {
            !annotations
                .iter()
                .any(|a| a.entry == existing.entry && a.description == existing.description)
        });
    }

    reconcile_wait_status(task, ctx)?;
    Ok(())
}

fn recurrence_cascade_enabled(headers: &HeaderMap, values: &BTreeMap<String, String>) -> bool {
    if let Some(raw) = headers
        .get("x-recurrence-confirmation")
        .and_then(|value| value.to_str().ok())
    {
        match RecurrenceConfirmation::parse(raw) {
            RecurrenceConfirmation::Yes => return true,
            RecurrenceConfirmation::No => return false,
            RecurrenceConfirmation::Prompt => {}
        }
    }
    recurrence_settings(values).confirmation == RecurrenceConfirmation::Yes
}

fn recurrence_task_active(status: TaskStatus) -> bool {
    !matches!(status, TaskStatus::Completed | TaskStatus::Deleted)
}

fn modification_has_regular_changes(modification: &TaskModification) -> bool {
    let set_present = modification
        .set
        .as_ref()
        .map(|s| {
            s.description.is_some()
                || s.project.is_some()
                || s.priority.is_some()
                || s.due.is_some()
                || s.scheduled.is_some()
                || s.wait.is_some()
                || s.until.is_some()
                || s.recur.is_some()
                || s.rtype.is_some()
                || s.udas.is_some()
        })
        .unwrap_or(false);
    set_present
        || modification
            .unset
            .as_ref()
            .map(|v| !v.is_empty())
            .unwrap_or(false)
        || modification
            .add_tags
            .as_ref()
            .map(|v| !v.is_empty())
            .unwrap_or(false)
        || modification
            .remove_tags
            .as_ref()
            .map(|v| !v.is_empty())
            .unwrap_or(false)
        || modification
            .add_depends
            .as_ref()
            .map(|v| !v.is_empty())
            .unwrap_or(false)
        || modification
            .remove_depends
            .as_ref()
            .map(|v| !v.is_empty())
            .unwrap_or(false)
}

fn modification_is_denotate_only(modification: &TaskModification) -> bool {
    !modification_has_regular_changes(modification)
        && modification.append_description.is_none()
        && modification.prepend_description.is_none()
        && modification
            .add_annotations
            .as_ref()
            .map(|v| v.is_empty())
            .unwrap_or(true)
        && modification
            .remove_annotations
            .as_ref()
            .map(|v| !v.is_empty())
            .unwrap_or(false)
}

async fn delete_task_record(
    conn: &Connection,
    profile: &str,
    all: &mut [DomainTask],
    idx: usize,
    now: &str,
    snapshots: &mut Vec<DomainTask>,
    hooks: &Hooks,
) -> Result<bool, ApiError> {
    let original = all[idx].clone();
    if original.status == TaskStatus::Deleted {
        return Ok(false);
    }
    let mut task = original.clone();
    task.status = TaskStatus::Deleted;
    if task.end.is_none() {
        task.end = Some(now.to_string());
    }
    task.modified = now.to_string();
    task.revision += 1;
    hooks.on_modify(&original, &mut task).await?;
    db::update_task(conn, profile, &task).await?;
    all[idx] = task.clone();
    push_unique_snapshot(snapshots, original);
    if let Some((old_parent, _)) = update_parent_mask(conn, profile, all, &task, now, hooks).await?
    {
        push_unique_snapshot(snapshots, old_parent);
    }
    Ok(true)
}

async fn delete_task_with_cascade(
    conn: &Connection,
    profile: &str,
    all: &mut Vec<DomainTask>,
    idx: usize,
    cascade: bool,
    now: &str,
    snapshots: &mut Vec<DomainTask>,
    touched: &mut HashSet<Uuid>,
    hooks: &Hooks,
) -> Result<DomainTask, ApiError> {
    let original = all[idx].clone();
    let uuid = original.uuid;
    delete_task_record(conn, profile, all, idx, now, snapshots, hooks).await?;
    if cascade {
        if let Some(parent_uuid) = original.parent {
            let sibling_uuids: Vec<Uuid> = all
                .iter()
                .filter(|t| {
                    t.uuid != uuid
                        && t.parent == Some(parent_uuid)
                        && recurrence_task_active(t.status)
                })
                .map(|t| t.uuid)
                .collect();
            for sibling_uuid in sibling_uuids {
                if let Some(sibling_idx) = all.iter().position(|t| t.uuid == sibling_uuid)
                    && recurrence_task_active(all[sibling_idx].status)
                {
                    touched.insert(sibling_uuid);
                    delete_task_record(conn, profile, all, sibling_idx, now, snapshots, hooks)
                        .await?;
                }
            }
            if let Some(parent_idx) = all.iter().position(|t| t.uuid == parent_uuid)
                && all[parent_idx].status != TaskStatus::Deleted
            {
                touched.insert(parent_uuid);
                delete_task_record(conn, profile, all, parent_idx, now, snapshots, hooks).await?;
            }
        } else if original.status == TaskStatus::Recurring {
            let child_uuids: Vec<Uuid> = all
                .iter()
                .filter(|t| t.parent == Some(uuid) && recurrence_task_active(t.status))
                .map(|t| t.uuid)
                .collect();
            for child_uuid in child_uuids {
                if let Some(child_idx) = all.iter().position(|t| t.uuid == child_uuid)
                    && recurrence_task_active(all[child_idx].status)
                {
                    touched.insert(child_uuid);
                    delete_task_record(conn, profile, all, child_idx, now, snapshots, hooks)
                        .await?;
                }
            }
        }
    }
    Ok(all[idx].clone())
}

async fn apply_modification_record(
    conn: &Connection,
    profile: &str,
    all: &mut Vec<DomainTask>,
    idx: usize,
    modification: &TaskModification,
    ctx: &TimeContext,
    now: &str,
    snapshots: &mut Vec<DomainTask>,
    hooks: &Hooks,
) -> Result<(), ApiError> {
    let original = all[idx].clone();
    let mut task = original.clone();
    apply_modification(&mut task, modification, all, ctx)?;
    task.modified = now.to_string();
    task.revision += 1;
    hooks.on_modify(&original, &mut task).await?;
    db::update_task(conn, profile, &task).await?;
    all[idx] = task.clone();
    push_unique_snapshot(snapshots, original);
    if let Some((old_parent, _)) = update_parent_mask(conn, profile, all, &task, now, hooks).await?
    {
        push_unique_snapshot(snapshots, old_parent);
    }
    Ok(())
}

async fn modify_task_with_cascade(
    conn: &Connection,
    profile: &str,
    all: &mut Vec<DomainTask>,
    idx: usize,
    modification: &TaskModification,
    cascade: bool,
    ctx: &TimeContext,
    now: &str,
    snapshots: &mut Vec<DomainTask>,
    touched: &mut HashSet<Uuid>,
    hooks: &Hooks,
) -> Result<DomainTask, ApiError> {
    let original = all[idx].clone();
    let uuid = original.uuid;
    apply_modification_record(
        conn,
        profile,
        all,
        idx,
        modification,
        ctx,
        now,
        snapshots,
        hooks,
    )
    .await?;
    if cascade {
        if let Some(parent_uuid) = original.parent {
            if !modification_is_denotate_only(modification) {
                let sibling_uuids: Vec<Uuid> = all
                    .iter()
                    .filter(|t| {
                        t.uuid != uuid
                            && t.parent == Some(parent_uuid)
                            && recurrence_task_active(t.status)
                    })
                    .map(|t| t.uuid)
                    .collect();
                for sibling_uuid in sibling_uuids {
                    if let Some(sibling_idx) = all.iter().position(|t| t.uuid == sibling_uuid)
                        && recurrence_task_active(all[sibling_idx].status)
                    {
                        touched.insert(sibling_uuid);
                        apply_modification_record(
                            conn,
                            profile,
                            all,
                            sibling_idx,
                            modification,
                            ctx,
                            now,
                            snapshots,
                            hooks,
                        )
                        .await?;
                    }
                }
                if let Some(parent_idx) = all.iter().position(|t| t.uuid == parent_uuid) {
                    touched.insert(parent_uuid);
                    apply_modification_record(
                        conn,
                        profile,
                        all,
                        parent_idx,
                        modification,
                        ctx,
                        now,
                        snapshots,
                        hooks,
                    )
                    .await?;
                }
            }
        } else if original.status == TaskStatus::Recurring
            && modification_has_regular_changes(modification)
        {
            let child_uuids: Vec<Uuid> = all
                .iter()
                .filter(|t| t.parent == Some(uuid) && recurrence_task_active(t.status))
                .map(|t| t.uuid)
                .collect();
            for child_uuid in child_uuids {
                if let Some(child_idx) = all.iter().position(|t| t.uuid == child_uuid)
                    && recurrence_task_active(all[child_idx].status)
                {
                    touched.insert(child_uuid);
                    apply_modification_record(
                        conn,
                        profile,
                        all,
                        child_idx,
                        modification,
                        ctx,
                        now,
                        snapshots,
                        hooks,
                    )
                    .await?;
                }
            }
        }
    }
    Ok(all[idx].clone())
}

fn is_recurrence_template(task: &DomainTask) -> bool {
    task.mask.is_some()
        || task.status == TaskStatus::Recurring
        || (task.parent.is_none() && task.recur.is_some())
}

async fn purge_task_with_cascade(
    conn: &Connection,
    profile: &str,
    all: &mut Vec<DomainTask>,
    idx: usize,
    cascade: bool,
    snapshots: &mut Vec<DomainTask>,
    touched: &mut HashSet<Uuid>,
) -> Result<(), ApiError> {
    let task = all[idx].clone();
    let mut purge_uuids = vec![task.uuid];
    if is_recurrence_template(&task) {
        let children: Vec<DomainTask> = all
            .iter()
            .filter(|t| t.parent == Some(task.uuid))
            .cloned()
            .collect();
        if let Some(child) = children.iter().find(|c| c.status != TaskStatus::Deleted) {
            let identifier = if child.id > 0 {
                child.id.to_string()
            } else {
                child.uuid.to_string()
            };
            return Err(ApiError::conflict(
                "recurrence_children_not_deleted",
                format!(
                    "Task '{}' is a recurrence template. Its child task {} must be deleted before it can be purged.",
                    task.description, identifier
                ),
            ));
        }
        if !children.is_empty() {
            if !cascade {
                return Err(ApiError::conflict(
                    "purge_aborted",
                    "Purge operation aborted.",
                ));
            }
            for child in &children {
                purge_uuids.push(child.uuid);
                touched.insert(child.uuid);
            }
        }
    }
    for uuid in purge_uuids {
        let Some(current_idx) = all.iter().position(|t| t.uuid == uuid) else {
            continue;
        };
        let snapshot = all[current_idx].clone();
        db::purge_task(conn, profile, uuid).await?;
        all.remove(current_idx);
        push_unique_snapshot(snapshots, snapshot);
    }
    Ok(())
}

async fn patch_task(
    State(state): State<crate::state::AppState>,
    Path(identifier): Path<String>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let profile = state.authenticate(&headers)?;
    let pairs = query_pairs(raw)?;
    let rc_pairs = parse_rc_overrides(&pairs);
    let modification: TaskModification = parse_json(&body)?;
    if modification.is_empty() {
        return Err(ApiError::validation_field(
            "body",
            "empty_modification",
            "at least one modification must be provided",
        ));
    }
    let guard = state.db.lock().await;
    let conn: &Connection = &guard;
    let (snapshot, ctx) = load_config_and_ctx(&state, conn, &headers, &profile, &rc_pairs).await?;
    let cascade = recurrence_cascade_enabled(&headers, &snapshot.values);
    let hook_engine = Hooks::from_request(&state, &headers, &snapshot.values, "modify");

    db::begin(conn).await?;
    let result: Result<DomainTask, ApiError> = async {
        let mut all = db::load_tasks(conn, &profile).await?;
        let idx = db::resolve_identifier(&all, &identifier)?;
        let snapshot = all[idx].clone();
        let etag = task_etag(&snapshot);
        check_if_match(&headers, &etag, true)?;
        let now = format_utc(ctx.now);
        let mut snapshots = Vec::new();
        let mut touched = HashSet::new();
        let task = modify_task_with_cascade(
            conn,
            &profile,
            &mut all,
            idx,
            &modification,
            cascade,
            &ctx,
            &now,
            &mut snapshots,
            &mut touched,
            &hook_engine,
        )
        .await?;
        record_undo(conn, &profile, "modify", &ctx, &snapshots, &[]).await?;
        Ok(task)
    }
    .await;

    let task = match result {
        Ok(task) => {
            db::commit(conn).await?;
            task
        }
        Err(err) => {
            db::rollback(conn).await;
            return Err(err);
        }
    };
    let api_task = api_task_after_write(
        conn,
        &profile,
        task.uuid,
        &ctx,
        &urgency_config(&snapshot.values),
    )
    .await?;
    Ok(json_response(
        StatusCode::OK,
        &api_task,
        Some(&task_etag(&task)),
    ))
}

async fn delete_task(
    State(state): State<crate::state::AppState>,
    Path(identifier): Path<String>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    let profile = state.authenticate(&headers)?;
    let pairs = query_pairs(raw)?;
    let rc_pairs = parse_rc_overrides(&pairs);
    let guard = state.db.lock().await;
    let conn: &Connection = &guard;
    let (snapshot, ctx) = load_config_and_ctx(&state, conn, &headers, &profile, &rc_pairs).await?;
    let cascade = recurrence_cascade_enabled(&headers, &snapshot.values);
    let hook_engine = Hooks::from_request(&state, &headers, &snapshot.values, "delete");

    db::begin(conn).await?;
    let result: Result<DomainTask, ApiError> = async {
        let mut all = db::load_tasks(conn, &profile).await?;
        let idx = db::resolve_identifier(&all, &identifier)?;
        let snapshot = all[idx].clone();
        let etag = task_etag(&snapshot);
        check_if_match(&headers, &etag, true)?;
        if snapshot.status == TaskStatus::Deleted {
            return Err(ApiError::conflict(
                "already_deleted",
                "task is already deleted",
            ));
        }
        let now = format_utc(ctx.now);
        let mut snapshots = Vec::new();
        let mut touched = HashSet::new();
        let task = delete_task_with_cascade(
            conn,
            &profile,
            &mut all,
            idx,
            cascade,
            &now,
            &mut snapshots,
            &mut touched,
            &hook_engine,
        )
        .await?;
        record_undo(conn, &profile, "delete", &ctx, &snapshots, &[]).await?;
        Ok(task)
    }
    .await;

    let task = match result {
        Ok(task) => {
            db::commit(conn).await?;
            task
        }
        Err(err) => {
            db::rollback(conn).await;
            return Err(err);
        }
    };
    let api_task = api_task_after_write(
        conn,
        &profile,
        task.uuid,
        &ctx,
        &urgency_config(&snapshot.values),
    )
    .await?;
    Ok(json_response(
        StatusCode::OK,
        &api_task,
        Some(&task_etag(&task)),
    ))
}

async fn complete_task(
    State(state): State<crate::state::AppState>,
    Path(identifier): Path<String>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    let profile = state.authenticate(&headers)?;
    let pairs = query_pairs(raw)?;
    let rc_pairs = parse_rc_overrides(&pairs);
    let guard = state.db.lock().await;
    let conn: &Connection = &guard;
    let (snapshot, ctx) = load_config_and_ctx(&state, conn, &headers, &profile, &rc_pairs).await?;
    let hook_engine = Hooks::from_request(&state, &headers, &snapshot.values, "complete");

    db::begin(conn).await?;
    let result: Result<(DomainTask, Vec<Uuid>, DomainTask), ApiError> = async {
        let mut all = db::load_tasks(conn, &profile).await?;
        let idx = db::resolve_identifier(&all, &identifier)?;
        let snapshot = all[idx].clone();
        let before = snapshot.clone();
        let mut task = snapshot.clone();
        let etag = task_etag(&task);
        check_if_match(&headers, &etag, false)?;
        if !matches!(task.status, TaskStatus::Pending | TaskStatus::Waiting) {
            return Err(ApiError::conflict(
                "invalid_status",
                format!("task with status '{}' cannot be completed", task.status),
            ));
        }
        let now_string = format_utc(ctx.now);
        task.status = TaskStatus::Completed;
        task.end = Some(now_string.clone());
        task.modified = now_string.clone();
        task.revision += 1;
        hook_engine.on_modify(&snapshot, &mut task).await?;
        db::update_task(conn, &profile, &task).await?;
        all[idx] = task.clone();
        let mut snapshots = vec![snapshot];
        if let Some((old_parent, _)) =
            update_parent_mask(conn, &profile, &mut all, &task, &now_string, &hook_engine).await?
        {
            push_unique_snapshot(&mut snapshots, old_parent);
        }
        let created_uuids = Vec::new();
        record_undo(conn, &profile, "complete", &ctx, &snapshots, &created_uuids).await?;
        Ok((task, created_uuids, before))
    }
    .await;

    let (task, created_uuids, before) = match result {
        Ok(outcome) => {
            db::commit(conn).await?;
            outcome
        }
        Err(err) => {
            db::rollback(conn).await;
            return Err(err);
        }
    };
    let api_task = api_task_after_write(
        conn,
        &profile,
        task.uuid,
        &ctx,
        &urgency_config(&snapshot.values),
    )
    .await?;
    let created = api_tasks_for_uuids(
        conn,
        &profile,
        &created_uuids,
        &ctx,
        &urgency_config(&snapshot.values),
    )
    .await?;
    let all_tasks = db::load_tasks(conn, &profile).await?;
    maybe_nag(&snapshot.values, &[before], &all_tasks, &ctx);
    let body = TaskMutationResult {
        task: api_task,
        created,
    };
    Ok(json_response(
        StatusCode::OK,
        &body,
        Some(&task_etag(&task)),
    ))
}

async fn start_task(
    State(state): State<crate::state::AppState>,
    Path(identifier): Path<String>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    let profile = state.authenticate(&headers)?;
    let pairs = query_pairs(raw)?;
    let rc_pairs = parse_rc_overrides(&pairs);
    let guard = state.db.lock().await;
    let conn: &Connection = &guard;
    let (snapshot, ctx) = load_config_and_ctx(&state, conn, &headers, &profile, &rc_pairs).await?;
    let hook_engine = Hooks::from_request(&state, &headers, &snapshot.values, "start");

    db::begin(conn).await?;
    let result: Result<(DomainTask, DomainTask), ApiError> = async {
        let mut all = db::load_tasks(conn, &profile).await?;
        let idx = db::resolve_identifier(&all, &identifier)?;
        let snapshot = all[idx].clone();
        let before = snapshot.clone();
        let mut task = snapshot.clone();
        let etag = task_etag(&task);
        check_if_match(&headers, &etag, false)?;
        if !matches!(task.status, TaskStatus::Pending | TaskStatus::Waiting) {
            return Err(ApiError::conflict(
                "invalid_status",
                format!("task with status '{}' cannot be started", task.status),
            ));
        }
        if task.start.is_some() {
            return Err(ApiError::conflict(
                "already_started",
                "task is already started",
            ));
        }
        let now = format_utc(ctx.now);
        task.start = Some(now.clone());
        reconcile_wait_status(&mut task, &ctx)?;
        task.modified = now.clone();
        task.revision += 1;
        hook_engine.on_modify(&snapshot, &mut task).await?;
        db::update_task(conn, &profile, &task).await?;
        all[idx] = task.clone();
        let mut snapshots = vec![snapshot];
        if let Some((old_parent, _)) =
            update_parent_mask(conn, &profile, &mut all, &task, &now, &hook_engine).await?
        {
            push_unique_snapshot(&mut snapshots, old_parent);
        }
        record_undo(conn, &profile, "start", &ctx, &snapshots, &[]).await?;
        Ok((task, before))
    }
    .await;

    let (task, before) = match result {
        Ok(task) => {
            db::commit(conn).await?;
            task
        }
        Err(err) => {
            db::rollback(conn).await;
            return Err(err);
        }
    };
    let api_task = api_task_after_write(
        conn,
        &profile,
        task.uuid,
        &ctx,
        &urgency_config(&snapshot.values),
    )
    .await?;
    let all_tasks = db::load_tasks(conn, &profile).await?;
    maybe_nag(&snapshot.values, &[before], &all_tasks, &ctx);
    Ok(json_response(
        StatusCode::OK,
        &api_task,
        Some(&task_etag(&task)),
    ))
}

async fn stop_task(
    State(state): State<crate::state::AppState>,
    Path(identifier): Path<String>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    let profile = state.authenticate(&headers)?;
    let pairs = query_pairs(raw)?;
    let rc_pairs = parse_rc_overrides(&pairs);
    let guard = state.db.lock().await;
    let conn: &Connection = &guard;
    let (snapshot, ctx) = load_config_and_ctx(&state, conn, &headers, &profile, &rc_pairs).await?;
    let hook_engine = Hooks::from_request(&state, &headers, &snapshot.values, "stop");

    db::begin(conn).await?;
    let result: Result<DomainTask, ApiError> = async {
        let mut all = db::load_tasks(conn, &profile).await?;
        let idx = db::resolve_identifier(&all, &identifier)?;
        let snapshot = all[idx].clone();
        let mut task = snapshot.clone();
        let etag = task_etag(&task);
        check_if_match(&headers, &etag, false)?;
        if task.start.is_none() {
            return Err(ApiError::conflict("not_started", "task is not started"));
        }
        let now = format_utc(ctx.now);
        task.start = None;
        task.modified = now.clone();
        task.revision += 1;
        hook_engine.on_modify(&snapshot, &mut task).await?;
        db::update_task(conn, &profile, &task).await?;
        all[idx] = task.clone();
        let mut snapshots = vec![snapshot];
        if let Some((old_parent, _)) =
            update_parent_mask(conn, &profile, &mut all, &task, &now, &hook_engine).await?
        {
            push_unique_snapshot(&mut snapshots, old_parent);
        }
        record_undo(conn, &profile, "stop", &ctx, &snapshots, &[]).await?;
        Ok(task)
    }
    .await;

    let task = match result {
        Ok(task) => {
            db::commit(conn).await?;
            task
        }
        Err(err) => {
            db::rollback(conn).await;
            return Err(err);
        }
    };
    let api_task = api_task_after_write(
        conn,
        &profile,
        task.uuid,
        &ctx,
        &urgency_config(&snapshot.values),
    )
    .await?;
    Ok(json_response(
        StatusCode::OK,
        &api_task,
        Some(&task_etag(&task)),
    ))
}

async fn count_collection(
    State(state): State<crate::state::AppState>,
    method: Method,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    if method != Method::from_bytes(b"QUERY").expect("valid method") {
        return Err(ApiError::method_not_allowed());
    }
    let profile = state.authenticate(&headers)?;
    let pairs = query_pairs(raw)?;
    let rc_pairs = parse_rc_overrides(&pairs);
    let query: TaskQuery = parse_json(&body)?;
    let guard = state.db.lock().await;
    let result: CountResult =
        query::run_count_query(&state, &guard, &headers, &profile, &query, &rc_pairs).await?;
    Ok(json_response(StatusCode::OK, &result, None))
}

async fn export_collection(
    State(state): State<crate::state::AppState>,
    method: Method,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    if method != Method::from_bytes(b"QUERY").expect("valid method") {
        return Err(ApiError::method_not_allowed());
    }
    let profile = state.authenticate(&headers)?;
    let pairs = query_pairs(raw)?;
    let rc_pairs = parse_rc_overrides(&pairs);
    let query: ExportQuery = parse_json(&body)?;
    let guard = state.db.lock().await;
    let tasks =
        query::run_export_query(&state, &guard, &headers, &profile, &query, &rc_pairs).await?;
    if has_accept(&headers, "application/x-ndjson") {
        let mut body = String::new();
        for task in &tasks {
            let line = serde_json::to_string(task)?;
            body.push_str(&line);
            body.push('\n');
        }
        let mut response = Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/x-ndjson")
            .body(Body::from(body))
            .map_err(|e| ApiError::internal(format!("failed to build response: {e}")))?;
        response.headers_mut().remove(header::CONTENT_LENGTH);
        Ok(response)
    } else {
        Ok(json_response(StatusCode::OK, &tasks, None))
    }
}

async fn list_projects(
    State(state): State<crate::state::AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let profile = state.authenticate(&headers)?;
    let guard = state.db.lock().await;
    let tasks = db::load_tasks(&guard, &profile).await?;
    let mut groups: BTreeMap<String, (i64, i64)> = BTreeMap::new();
    for task in &tasks {
        let Some(project) = task.project.as_ref().filter(|p| !p.is_empty()) else {
            continue;
        };
        let entry = groups.entry(project.clone()).or_insert((0, 0));
        entry.1 += 1;
        if matches!(task.status, TaskStatus::Pending | TaskStatus::Waiting) {
            entry.0 += 1;
        }
    }
    let projects = groups
        .into_iter()
        .map(
            |(name, (pending_count, total_count))| taskpacifist_api::ProjectSummary {
                name,
                pending_count,
                total_count,
            },
        )
        .collect();
    Ok(json_response(
        StatusCode::OK,
        &ProjectsResponse { projects },
        None,
    ))
}

async fn list_tags(
    State(state): State<crate::state::AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let profile = state.authenticate(&headers)?;
    let guard = state.db.lock().await;
    let tasks = db::load_tasks(&guard, &profile).await?;
    let mut counts: BTreeMap<String, i64> = BTreeMap::new();
    for task in &tasks {
        for tag in &task.tags {
            let entry = counts.entry(tag.clone()).or_insert(0);
            if matches!(
                task.status,
                TaskStatus::Pending | TaskStatus::Waiting | TaskStatus::Recurring
            ) {
                *entry += 1;
            }
        }
    }
    let tags = counts
        .into_iter()
        .map(|(name, pending_count)| taskpacifist_api::TagSummary {
            name,
            pending_count,
        })
        .collect();
    Ok(json_response(StatusCode::OK, &TagsResponse { tags }, None))
}

async fn list_reports_handler(
    State(state): State<crate::state::AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let profile = state.authenticate(&headers)?;
    let guard = state.db.lock().await;
    let reports = query::list_reports(&guard, &profile).await?;
    Ok(json_response(
        StatusCode::OK,
        &ReportsResponse { reports },
        None,
    ))
}

fn stored_filter_to_api(raw: &str) -> Result<ApiFilter, ApiError> {
    serde_json::from_str::<ApiFilter>(raw)
        .map_err(|e| ApiError::internal(format!("invalid stored context filter: {e}")))
}

async fn list_contexts_handler(
    State(state): State<crate::state::AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let profile = state.authenticate(&headers)?;
    let guard = state.db.lock().await;
    let stored = db::load_contexts(&guard, &profile).await?;
    let active = db::get_active_context(&guard, &profile).await?;
    let mut contexts = Vec::with_capacity(stored.len());
    for item in stored {
        contexts.push(Context {
            active: active.as_deref() == Some(item.name.as_str()),
            name: item.name,
            description: item.description.filter(|d| !d.is_empty()),
            filter: stored_filter_to_api(&item.filter)?,
        });
    }
    Ok(json_response(
        StatusCode::OK,
        &ContextsResponse { contexts, active },
        None,
    ))
}

async fn get_active_context_handler(
    State(state): State<crate::state::AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let profile = state.authenticate(&headers)?;
    let guard = state.db.lock().await;
    let name = db::get_active_context(&guard, &profile).await?;
    Ok(json_response(StatusCode::OK, &ActiveContext { name }, None))
}

async fn set_active_context_handler(
    State(state): State<crate::state::AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let profile = state.authenticate(&headers)?;
    let request: ActiveContext = parse_json(&body)?;
    let guard = state.db.lock().await;
    if let Some(name) = &request.name {
        if db::load_context(&guard, &profile, name).await?.is_none() {
            return Err(ApiError::not_found(format!(
                "context '{name}' is not defined"
            )));
        }
    }
    db::set_active_context(&guard, &profile, request.name.as_deref()).await?;
    Ok(json_response(StatusCode::OK, &request, None))
}

fn valid_context_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

async fn put_context_handler(
    State(state): State<crate::state::AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let profile = state.authenticate(&headers)?;
    if !valid_context_name(&name) {
        return Err(ApiError::validation_field(
            "name",
            "invalid_context_name",
            "context name may contain letters, digits, '_', '.' and '-'",
        ));
    }
    let definition: ContextDefinition = parse_json(&body)?;
    let stored = serde_json::to_string(&definition.filter)?;
    let description = definition
        .description
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty());
    let guard = state.db.lock().await;
    db::save_context(&guard, &profile, &name, description, &stored).await?;
    let active = db::get_active_context(&guard, &profile).await?;
    let context = Context {
        active: active.as_deref() == Some(name.as_str()),
        name,
        description: description.map(str::to_string),
        filter: definition.filter,
    };
    Ok(json_response(StatusCode::OK, &context, None))
}

async fn delete_context_handler(
    State(state): State<crate::state::AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let profile = state.authenticate(&headers)?;
    let guard = state.db.lock().await;
    if !db::delete_context(&guard, &profile, &name).await? {
        return Err(ApiError::not_found(format!(
            "context '{name}' is not defined"
        )));
    }
    Ok(empty_response(StatusCode::NO_CONTENT, &[]))
}

const IMPORT_KNOWN_KEYS: &[&str] = &[
    "id",
    "uuid",
    "description",
    "status",
    "project",
    "priority",
    "due",
    "scheduled",
    "wait",
    "until",
    "entry",
    "modified",
    "start",
    "end",
    "recur",
    "rtype",
    "mask",
    "imask",
    "parent",
    "tags",
    "annotations",
    "depends",
    "urgency",
    "udas",
];

fn import_field(obj: &Map<String, Value>, key: &str) -> Result<Option<Option<String>>, ApiError> {
    match obj.get(key) {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(Value::String(s)) => Ok(Some(Some(s.clone()))),
        Some(Value::Number(n)) => Ok(Some(Some(n.to_string()))),
        Some(Value::Bool(b)) => Ok(Some(Some(b.to_string()))),
        Some(_) => Err(ApiError::validation_field(
            key,
            "invalid_import_field",
            format!("field '{key}' must be a string or null"),
        )),
    }
}

fn import_opt_string(
    target: &mut Option<String>,
    obj: &Map<String, Value>,
    key: &str,
) -> Result<(), ApiError> {
    if let Some(value) = import_field(obj, key)? {
        *target = value
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
    }
    Ok(())
}

fn import_date(
    target: &mut Option<String>,
    obj: &Map<String, Value>,
    key: &str,
    ctx: &TimeContext,
) -> Result<bool, ApiError> {
    if let Some(value) = import_field(obj, key)? {
        *target = match value {
            None => None,
            Some(raw) if raw.trim().is_empty() => None,
            Some(raw) => {
                Some(format_utc(parse_datetime(&raw, ctx).map_err(|e| {
                    ApiError::validation_field(key, "invalid_date", e)
                })?))
            }
        };
        return Ok(true);
    }
    Ok(false)
}

fn import_uuid_list(value: &Value, key: &str) -> Result<Vec<Uuid>, ApiError> {
    let strings: Vec<String> = match value {
        Value::Null => Vec::new(),
        Value::String(s) => s
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
        Value::Array(items) => items
            .iter()
            .map(|item| {
                item.as_str().map(str::to_string).ok_or_else(|| {
                    ApiError::validation_field(
                        key,
                        "invalid_dependency",
                        "dependency must be a UUID string",
                    )
                })
            })
            .collect::<Result<Vec<_>, _>>()?,
        _ => {
            return Err(ApiError::validation_field(
                key,
                "invalid_dependency",
                "depends must be a comma-separated string or array",
            ));
        }
    };
    let mut out = Vec::new();
    for item in strings {
        let uuid = Uuid::parse_str(item.trim()).map_err(|_| {
            ApiError::validation_field(
                key,
                "invalid_dependency",
                format!("invalid dependency UUID '{item}'"),
            )
        })?;
        if !out.contains(&uuid) {
            out.push(uuid);
        }
    }
    Ok(out)
}

async fn import_tasks(
    State(state): State<crate::state::AppState>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let profile = state.authenticate(&headers)?;
    let pairs = query_pairs(raw)?;
    let rc_pairs = parse_rc_overrides(&pairs);
    if body.is_empty() {
        return Err(ApiError::bad_request("import body is empty"));
    }
    let is_ndjson = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.to_ascii_lowercase().contains("ndjson"))
        .unwrap_or(false);
    let objects: Vec<Value> = if is_ndjson {
        let text = std::str::from_utf8(&body)
            .map_err(|_| ApiError::bad_request("import body is not valid UTF-8"))?;
        let mut parsed = Vec::new();
        for (idx, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let value: Value = serde_json::from_str(line).map_err(|e| {
                ApiError::bad_request(format!("invalid JSON on line {}: {e}", idx + 1))
            })?;
            parsed.push(value);
        }
        parsed
    } else {
        let value: Value = parse_json(&body)?;
        match value {
            Value::Array(items) => items,
            Value::Object(_) => vec![value],
            _ => {
                return Err(ApiError::validation_field(
                    "body",
                    "invalid_import",
                    "import body must be a JSON object or array",
                ));
            }
        }
    };

    let guard = state.db.lock().await;
    let conn: &Connection = &guard;
    let (snapshot, ctx) = load_config_and_ctx(&state, conn, &headers, &profile, &rc_pairs).await?;
    let now_string = format_utc(ctx.now);
    let hook_engine = Hooks::from_request(&state, &headers, &snapshot.values, "import");

    db::begin(conn).await?;
    let result: Result<(i64, i64, Vec<Uuid>), ApiError> = async {
        let mut all = db::load_tasks(conn, &profile).await?;
        let mut imported = 0i64;
        let mut merged = 0i64;
        let mut affected: Vec<Uuid> = Vec::new();
        let mut snapshots: Vec<DomainTask> = Vec::new();
        let mut created_uuids: Vec<Uuid> = Vec::new();

        for value in objects {
            let obj = value.as_object().ok_or_else(|| {
                ApiError::validation_field(
                    "body",
                    "invalid_import",
                    "each imported task must be an object",
                )
            })?;
            let imported_uuid = match obj.get("uuid") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) if s.trim().is_empty() => None,
                Some(Value::String(s)) => Some(Uuid::parse_str(s.trim()).map_err(|_| {
                    ApiError::validation_field(
                        "uuid",
                        "invalid_uuid",
                        format!("invalid UUID '{s}'"),
                    )
                })?),
                Some(_) => {
                    return Err(ApiError::validation_field(
                        "uuid",
                        "invalid_uuid",
                        "uuid must be a string",
                    ));
                }
            };
            let existing_idx = imported_uuid.and_then(|u| all.iter().position(|t| t.uuid == u));
            let mut task = if let Some(idx) = existing_idx {
                all[idx].clone()
            } else {
                let id = db::allocate_task_id(conn, &profile).await?;
                DomainTask {
                    uuid: imported_uuid.unwrap_or_else(Uuid::new_v4),
                    id,
                    description: String::new(),
                    status: TaskStatus::Pending,
                    project: None,
                    priority: None,
                    due: None,
                    scheduled: None,
                    wait: None,
                    until: None,
                    entry: now_string.clone(),
                    modified: now_string.clone(),
                    start: None,
                    end: None,
                    recur: None,
                    rtype: None,
                    mask: None,
                    imask: None,
                    parent: None,
                    tags: Vec::new(),
                    annotations: Vec::new(),
                    depends: Vec::new(),
                    udas: Map::new(),
                    revision: 1,
                }
            };

            let status_present = matches!(obj.get("status"), Some(Value::String(_)));
            if let Some(value) = import_field(obj, "status")? {
                match value {
                    Some(s) => {
                        task.status = TaskStatus::parse(&s).ok_or_else(|| {
                            ApiError::validation_field(
                                "status",
                                "invalid_status",
                                format!("invalid status '{s}'"),
                            )
                        })?;
                    }
                    None => {
                        return Err(ApiError::validation_field(
                            "status",
                            "invalid_status",
                            "status cannot be null",
                        ));
                    }
                }
            }
            if let Some(value) = import_field(obj, "description")? {
                match value {
                    Some(s) if !s.trim().is_empty() => task.description = s,
                    Some(_) => {
                        return Err(ApiError::validation_field(
                            "description",
                            "required",
                            "description must not be empty",
                        ));
                    }
                    None => {
                        return Err(ApiError::validation_field(
                            "description",
                            "required",
                            "description cannot be null",
                        ));
                    }
                }
            }
            if task.description.trim().is_empty() {
                return Err(ApiError::validation_field(
                    "description",
                    "required",
                    "description is required",
                ));
            }

            import_opt_string(&mut task.project, obj, "project")?;
            if let Some(value) = import_field(obj, "priority")? {
                task.priority = match value {
                    Some(p) if !p.trim().is_empty() => {
                        validate_priority(p.trim())?;
                        Some(p.trim().to_string())
                    }
                    _ => None,
                };
            }
            import_date(&mut task.due, obj, "due", &ctx)?;
            import_date(&mut task.scheduled, obj, "scheduled", &ctx)?;
            let wait_changed = import_date(&mut task.wait, obj, "wait", &ctx)?;
            import_date(&mut task.until, obj, "until", &ctx)?;
            import_date(&mut task.start, obj, "start", &ctx)?;
            import_date(&mut task.end, obj, "end", &ctx)?;
            if let Some(value) = import_field(obj, "entry")? {
                if let Some(raw) = value.filter(|s| !s.trim().is_empty()) {
                    task.entry = format_utc(
                        parse_datetime(&raw, &ctx)
                            .map_err(|e| ApiError::validation_field("entry", "invalid_date", e))?,
                    );
                }
            }
            if let Some(value) = import_field(obj, "modified")? {
                task.modified =
                    match value.filter(|s| !s.trim().is_empty()) {
                        Some(raw) => format_utc(parse_datetime(&raw, &ctx).map_err(|e| {
                            ApiError::validation_field("modified", "invalid_date", e)
                        })?),
                        None => now_string.clone(),
                    };
            } else {
                task.modified = now_string.clone();
            }
            import_opt_string(&mut task.recur, obj, "recur")?;
            if let Some(value) = import_field(obj, "rtype")? {
                task.rtype = match value.filter(|s| !s.trim().is_empty()) {
                    Some(rt) => {
                        if !matches!(rt.as_str(), "periodic" | "chained") {
                            return Err(ApiError::validation_field(
                                "rtype",
                                "invalid_rtype",
                                "rtype must be periodic or chained",
                            ));
                        }
                        Some(rt)
                    }
                    None => None,
                };
            }
            import_opt_string(&mut task.mask, obj, "mask")?;
            if let Some(value) = import_field(obj, "imask")? {
                task.imask = match value.filter(|s| !s.trim().is_empty()) {
                    Some(raw) => Some(raw.trim().parse::<i64>().map_err(|_| {
                        ApiError::validation_field(
                            "imask",
                            "invalid_imask",
                            "imask must be an integer",
                        )
                    })?),
                    None => None,
                };
            }
            if let Some(value) = import_field(obj, "parent")? {
                task.parent = match value.filter(|s| !s.trim().is_empty()) {
                    Some(raw) => Some(Uuid::parse_str(raw.trim()).map_err(|_| {
                        ApiError::validation_field(
                            "parent",
                            "invalid_uuid",
                            "parent must be a UUID",
                        )
                    })?),
                    None => None,
                };
            }

            if let Some(value) = obj.get("tags") {
                task.tags = match value {
                    Value::Null => Vec::new(),
                    Value::Array(items) => {
                        let tags: Vec<String> = items
                            .iter()
                            .map(|item| {
                                item.as_str().map(str::to_string).ok_or_else(|| {
                                    ApiError::validation_field(
                                        "tags",
                                        "invalid_tags",
                                        "tags must be an array of strings",
                                    )
                                })
                            })
                            .collect::<Result<Vec<_>, _>>()?;
                        normalize_tags(&tags)
                    }
                    _ => {
                        return Err(ApiError::validation_field(
                            "tags",
                            "invalid_tags",
                            "tags must be an array of strings",
                        ));
                    }
                };
            }
            if let Some(value) = obj.get("annotations") {
                task.annotations = match value {
                    Value::Null => Vec::new(),
                    Value::Array(items) => {
                        let mut annotations = Vec::new();
                        for item in items {
                            let ann = item.as_object().ok_or_else(|| {
                                ApiError::validation_field(
                                    "annotations",
                                    "invalid_annotation",
                                    "annotations must be objects",
                                )
                            })?;
                            let description = ann
                                .get("description")
                                .and_then(|v| v.as_str())
                                .filter(|s| !s.trim().is_empty())
                                .ok_or_else(|| {
                                    ApiError::validation_field(
                                        "annotations",
                                        "invalid_annotation",
                                        "annotation description is required",
                                    )
                                })?
                                .to_string();
                            let entry = match ann.get("entry").and_then(|v| v.as_str()) {
                                Some(raw) if !raw.trim().is_empty() => {
                                    format_utc(parse_datetime(raw, &ctx).map_err(|e| {
                                        ApiError::validation_field("annotations", "invalid_date", e)
                                    })?)
                                }
                                _ => now_string.clone(),
                            };
                            annotations.push(DomainAnnotation { entry, description });
                        }
                        annotations
                    }
                    _ => {
                        return Err(ApiError::validation_field(
                            "annotations",
                            "invalid_annotation",
                            "annotations must be an array",
                        ));
                    }
                };
            }
            if let Some(value) = obj.get("depends") {
                task.depends = import_uuid_list(value, "depends")?;
            }
            if let Some(value) = obj.get("udas") {
                match value {
                    Value::Null => task.udas.clear(),
                    Value::Object(map) => {
                        for (key, val) in map {
                            if val.is_null() {
                                task.udas.remove(key);
                            } else {
                                task.udas.insert(key.clone(), val.clone());
                            }
                        }
                    }
                    _ => {
                        return Err(ApiError::validation_field(
                            "udas",
                            "invalid_udas",
                            "udas must be an object",
                        ));
                    }
                }
            }
            for (key, val) in obj {
                if !IMPORT_KNOWN_KEYS.contains(&key.as_str()) && !val.is_null() {
                    task.udas.insert(key.clone(), val.clone());
                }
            }

            if !status_present {
                if task.recur.is_some()
                    && task.due.is_some()
                    && task.parent.is_none()
                    && task.imask.is_none()
                {
                    task.status = TaskStatus::Recurring;
                } else {
                    reconcile_wait_status(&mut task, &ctx)?;
                }
            } else if wait_changed && matches!(task.status, TaskStatus::Pending) {
                reconcile_wait_status(&mut task, &ctx)?;
            }
            if task.status == TaskStatus::Recurring && task.rtype.is_none() {
                task.rtype = Some("periodic".to_string());
            }

            if let Some(idx) = existing_idx {
                let original = all[idx].clone();
                snapshots.push(original.clone());
                task.revision += 1;
                hook_engine.on_modify(&original, &mut task).await?;
                db::update_task(conn, &profile, &task).await?;
                all[idx] = task.clone();
                merged += 1;
            } else {
                hook_engine.on_add(&mut task).await?;
                db::insert_task(conn, &profile, &task).await?;
                all.push(task.clone());
                created_uuids.push(task.uuid);
                imported += 1;
            }
            if !affected.contains(&task.uuid) {
                affected.push(task.uuid);
            }
        }
        record_undo(conn, &profile, "import", &ctx, &snapshots, &created_uuids).await?;
        Ok((imported, merged, affected))
    }
    .await;

    let (imported, merged, affected) = match result {
        Ok(outcome) => {
            db::commit(conn).await?;
            outcome
        }
        Err(err) => {
            db::rollback(conn).await;
            return Err(err);
        }
    };

    let all = db::load_tasks(conn, &profile).await?;
    let urgency = urgency_config(&snapshot.values);
    let computed = compute_all_with_config(&all, &ctx, &urgency);
    let mut seen = HashSet::new();
    let mut tasks = Vec::new();
    for uuid in affected {
        if !seen.insert(uuid) {
            continue;
        }
        if let Some(task) = all.iter().find(|t| t.uuid == uuid) {
            let c = computed
                .get(&uuid)
                .cloned()
                .unwrap_or_else(default_computed);
            tasks.push(Task::from_domain(task, &c));
        }
    }
    Ok(json_response(
        StatusCode::OK,
        &ImportResult {
            imported,
            merged,
            tasks,
        },
        None,
    ))
}

struct ActionItem {
    updated: Option<DomainTask>,
    created: Vec<DomainTask>,
    snapshots: Vec<DomainTask>,
}

fn action_error(identifier: Option<String>, err: ApiError) -> ActionError {
    ActionError::new(
        identifier,
        err.code,
        err.detail.unwrap_or_else(|| err.title.clone()),
    )
}

fn maybe_nag(
    config: &BTreeMap<String, String>,
    modified: &[DomainTask],
    current: &[DomainTask],
    ctx: &TimeContext,
) {
    let Some(message) = config
        .get("nag")
        .map(|value| value.as_str())
        .filter(|value| !value.is_empty())
    else {
        return;
    };
    if modified.is_empty() {
        return;
    }
    let urgency_cfg = urgency_config(config);
    let current_computed = compute_all_with_config(current, ctx, &urgency_cfg);
    for before in modified {
        if before.tags.iter().any(|tag| tag == "nonag") {
            continue;
        }
        let mut scenario = current.to_vec();
        let mut replaced = false;
        for task in &mut scenario {
            if task.uuid == before.uuid {
                *task = before.clone();
                replaced = true;
                break;
            }
        }
        if !replaced {
            scenario.push(before.clone());
        }
        let scenario_computed = compute_all_with_config(&scenario, ctx, &urgency_cfg);
        let Some(before_urgency) = scenario_computed.get(&before.uuid).map(|c| c.urgency) else {
            continue;
        };
        for candidate in current {
            if candidate.uuid == before.uuid {
                continue;
            }
            let Some(computed) = current_computed.get(&candidate.uuid) else {
                continue;
            };
            if computed.virtual_tags.iter().any(|tag| tag == "READY")
                && before_urgency < computed.urgency
            {
                hooks::push_feedback(message.to_string());
                return;
            }
        }
    }
}

async fn apply_task_action(
    State(state): State<crate::state::AppState>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let profile = state.authenticate(&headers)?;
    let pairs = query_pairs(raw)?;
    let rc_pairs = parse_rc_overrides(&pairs);
    let request: TaskActionRequest = parse_json(&body)?;
    let action = request.action.as_str();
    if !matches!(
        action,
        "complete"
            | "delete"
            | "start"
            | "stop"
            | "purge"
            | "modify"
            | "annotate"
            | "denotate"
            | "duplicate"
    ) {
        return Err(ApiError::validation_field(
            "action",
            "invalid_action",
            format!("unknown action '{action}'"),
        ));
    }
    if action == "modify" {
        let empty = request
            .modification
            .as_ref()
            .map(|m| m.is_empty())
            .unwrap_or(true);
        if empty {
            return Err(ApiError::validation_field(
                "modification",
                "required",
                "modification is required for the modify action",
            ));
        }
    }
    if action == "annotate"
        && request
            .annotation
            .as_ref()
            .map(|a| a.description.trim().is_empty())
            .unwrap_or(true)
    {
        return Err(ApiError::validation_field(
            "annotation",
            "required",
            "annotation with description is required for the annotate action",
        ));
    }

    let guard = state.db.lock().await;
    let conn: &Connection = &guard;
    let (snapshot, ctx) = load_config_and_ctx(&state, conn, &headers, &profile, &rc_pairs).await?;
    let case_sensitive = search_case_sensitive(&snapshot.values);
    let cascade = recurrence_cascade_enabled(&headers, &snapshot.values);
    let hook_engine = Hooks::from_request(&state, &headers, &snapshot.values, action);
    db::begin(conn).await?;

    let outcome: Result<(Vec<Uuid>, Vec<Uuid>, Vec<ActionError>, i64, Vec<DomainTask>), ApiError> =
        async {
            let selected = query::select_for_action(
                &state,
                conn,
                &headers,
                &profile,
                &request.filter,
                request.context.as_deref(),
                &rc_pairs,
            )
            .await?;
            let matched = selected.tasks.len() as i64;
            let mut all = db::load_tasks(conn, &profile).await?;
            let mut snapshots: Vec<DomainTask> = Vec::new();
            let mut created_uuids: Vec<Uuid> = Vec::new();
            let mut updated_uuids: Vec<Uuid> = Vec::new();
            let mut errors: Vec<ActionError> = Vec::new();
            let mut cascade_touched: HashSet<Uuid> = HashSet::new();
            let mut nag_candidates: Vec<DomainTask> = Vec::new();

            for selected_task in &selected.tasks {
                let uuid = selected_task.uuid;
                let identifier = Some(selected_task.uuid.to_string());
                let already_cascaded = matches!(action, "delete" | "modify" | "annotate" | "purge")
                    && cascade_touched.contains(&uuid);
                let result: Result<ActionItem, ActionError> = async {
                    if already_cascaded {
                        return Ok(ActionItem {
                            updated: None,
                            created: Vec::new(),
                            snapshots: Vec::new(),
                        });
                    }
                    let idx = all.iter().position(|t| t.uuid == uuid).ok_or_else(|| {
                        ActionError::new(identifier.clone(), "not_found", "task no longer exists")
                    })?;
                    let current = all[idx].clone();
                    let now_string = format_utc(ctx.now);
                    match action {
                        "complete" => {
                            if !matches!(current.status, TaskStatus::Pending | TaskStatus::Waiting)
                            {
                                return Err(ActionError::new(
                                    identifier.clone(),
                                    "invalid_status",
                                    format!(
                                        "task with status '{}' cannot be completed",
                                        current.status
                                    ),
                                ));
                            }
                            nag_candidates.push(current.clone());
                            let mut task = current.clone();
                            task.status = TaskStatus::Completed;
                            task.end = Some(now_string.clone());
                            task.modified = now_string.clone();
                            task.revision += 1;
                            hook_engine
                                .on_modify(&current, &mut task)
                                .await
                                .map_err(|e| action_error(identifier.clone(), e.into()))?;
                            db::update_task(conn, &profile, &task)
                                .await
                                .map_err(|e| action_error(identifier.clone(), e))?;
                            all[idx] = task.clone();
                            let mut snapshots = vec![current];
                            if let Some((old_parent, _)) = update_parent_mask(
                                conn,
                                &profile,
                                &mut all,
                                &task,
                                &now_string,
                                &hook_engine,
                            )
                            .await
                            .map_err(|e| action_error(identifier.clone(), e))?
                            {
                                push_unique_snapshot(&mut snapshots, old_parent);
                            }
                            Ok(ActionItem {
                                updated: Some(task),
                                created: Vec::new(),
                                snapshots,
                            })
                        }
                        "delete" => {
                            if current.status == TaskStatus::Deleted {
                                return Err(ActionError::new(
                                    identifier.clone(),
                                    "already_deleted",
                                    "task is already deleted",
                                ));
                            }
                            let mut snapshots = Vec::new();
                            let task = delete_task_with_cascade(
                                conn,
                                &profile,
                                &mut all,
                                idx,
                                cascade,
                                &now_string,
                                &mut snapshots,
                                &mut cascade_touched,
                                &hook_engine,
                            )
                            .await
                            .map_err(|e| action_error(identifier.clone(), e))?;
                            Ok(ActionItem {
                                updated: Some(task),
                                created: Vec::new(),
                                snapshots,
                            })
                        }
                        "start" => {
                            if !matches!(current.status, TaskStatus::Pending | TaskStatus::Waiting)
                            {
                                return Err(ActionError::new(
                                    identifier.clone(),
                                    "invalid_status",
                                    format!(
                                        "task with status '{}' cannot be started",
                                        current.status
                                    ),
                                ));
                            }
                            if current.start.is_some() {
                                return Err(ActionError::new(
                                    identifier.clone(),
                                    "already_started",
                                    "task is already started",
                                ));
                            }
                            nag_candidates.push(current.clone());
                            let mut task = current.clone();
                            task.start = Some(now_string.clone());
                            reconcile_wait_status(&mut task, &ctx)
                                .map_err(|e| action_error(identifier.clone(), e))?;
                            task.modified = now_string.clone();
                            task.revision += 1;
                            hook_engine
                                .on_modify(&current, &mut task)
                                .await
                                .map_err(|e| action_error(identifier.clone(), e.into()))?;
                            db::update_task(conn, &profile, &task)
                                .await
                                .map_err(|e| action_error(identifier.clone(), e))?;
                            all[idx] = task.clone();
                            let mut snapshots = vec![current];
                            if let Some((old_parent, _)) = update_parent_mask(
                                conn,
                                &profile,
                                &mut all,
                                &task,
                                &now_string,
                                &hook_engine,
                            )
                            .await
                            .map_err(|e| action_error(identifier.clone(), e))?
                            {
                                push_unique_snapshot(&mut snapshots, old_parent);
                            }
                            Ok(ActionItem {
                                updated: Some(task),
                                created: Vec::new(),
                                snapshots,
                            })
                        }
                        "stop" => {
                            if current.start.is_none() {
                                return Err(ActionError::new(
                                    identifier.clone(),
                                    "not_started",
                                    "task is not started",
                                ));
                            }
                            let mut task = current.clone();
                            task.start = None;
                            task.modified = now_string.clone();
                            task.revision += 1;
                            hook_engine
                                .on_modify(&current, &mut task)
                                .await
                                .map_err(|e| action_error(identifier.clone(), e.into()))?;
                            db::update_task(conn, &profile, &task)
                                .await
                                .map_err(|e| action_error(identifier.clone(), e))?;
                            all[idx] = task.clone();
                            let mut snapshots = vec![current];
                            if let Some((old_parent, _)) = update_parent_mask(
                                conn,
                                &profile,
                                &mut all,
                                &task,
                                &now_string,
                                &hook_engine,
                            )
                            .await
                            .map_err(|e| action_error(identifier.clone(), e))?
                            {
                                push_unique_snapshot(&mut snapshots, old_parent);
                            }
                            Ok(ActionItem {
                                updated: Some(task),
                                created: Vec::new(),
                                snapshots,
                            })
                        }
                        "purge" => {
                            let mut snapshots = Vec::new();
                            purge_task_with_cascade(
                                conn,
                                &profile,
                                &mut all,
                                idx,
                                cascade,
                                &mut snapshots,
                                &mut cascade_touched,
                            )
                            .await
                            .map_err(|e| action_error(identifier.clone(), e))?;
                            Ok(ActionItem {
                                updated: None,
                                created: Vec::new(),
                                snapshots,
                            })
                        }
                        "modify" => {
                            let modification = request
                                .modification
                                .as_ref()
                                .expect("validated modification");
                            let mut snapshots = Vec::new();
                            let task = modify_task_with_cascade(
                                conn,
                                &profile,
                                &mut all,
                                idx,
                                modification,
                                cascade,
                                &ctx,
                                &now_string,
                                &mut snapshots,
                                &mut cascade_touched,
                                &hook_engine,
                            )
                            .await
                            .map_err(|e| action_error(identifier.clone(), e))?;
                            Ok(ActionItem {
                                updated: Some(task),
                                created: Vec::new(),
                                snapshots,
                            })
                        }
                        "annotate" => {
                            let annotation =
                                request.annotation.as_ref().expect("validated annotation");
                            let modification = TaskModification {
                                add_annotations: Some(vec![taskpacifist_api::AnnotationInput {
                                    description: annotation.description.trim().to_string(),
                                    entry: annotation.entry.clone(),
                                }]),
                                ..Default::default()
                            };
                            let mut snapshots = Vec::new();
                            let task = modify_task_with_cascade(
                                conn,
                                &profile,
                                &mut all,
                                idx,
                                &modification,
                                cascade,
                                &ctx,
                                &now_string,
                                &mut snapshots,
                                &mut cascade_touched,
                                &hook_engine,
                            )
                            .await
                            .map_err(|e| action_error(identifier.clone(), e))?;
                            Ok(ActionItem {
                                updated: Some(task),
                                created: Vec::new(),
                                snapshots,
                            })
                        }
                        "denotate" => {
                            let mut task = current.clone();
                            let before = task.annotations.len();
                            match request.annotation_pattern.as_deref() {
                                Some(pattern) if !pattern.trim().is_empty() => {
                                    if case_sensitive {
                                        task.annotations
                                            .retain(|ann| !ann.description.contains(pattern));
                                    } else {
                                        let needle = pattern.to_lowercase();
                                        task.annotations.retain(|ann| {
                                            !ann.description.to_lowercase().contains(&needle)
                                        });
                                    }
                                    if task.annotations.len() == before {
                                        return Err(ActionError::new(
                                            identifier.clone(),
                                            "no_match",
                                            format!("no annotation matches '{pattern}'"),
                                        ));
                                    }
                                }
                                _ => {
                                    if task.annotations.pop().is_none() {
                                        return Err(ActionError::new(
                                            identifier.clone(),
                                            "no_annotations",
                                            "task has no annotations",
                                        ));
                                    }
                                }
                            }
                            task.modified = now_string;
                            task.revision += 1;
                            hook_engine
                                .on_modify(&current, &mut task)
                                .await
                                .map_err(|e| action_error(identifier.clone(), e.into()))?;
                            db::update_task(conn, &profile, &task)
                                .await
                                .map_err(|e| action_error(identifier.clone(), e))?;
                            all[idx] = task.clone();
                            Ok(ActionItem {
                                updated: Some(task),
                                created: Vec::new(),
                                snapshots: vec![current],
                            })
                        }
                        "duplicate" => {
                            let new_id = db::allocate_task_id(conn, &profile)
                                .await
                                .map_err(|e| action_error(identifier.clone(), e))?;
                            let mut copy = duplicate_domain(&current, new_id, &now_string);
                            reconcile_wait_status(&mut copy, &ctx)
                                .map_err(|e| action_error(identifier.clone(), e))?;
                            hook_engine
                                .on_add(&mut copy)
                                .await
                                .map_err(|e| action_error(identifier.clone(), e.into()))?;
                            db::insert_task(conn, &profile, &copy)
                                .await
                                .map_err(|e| action_error(identifier.clone(), e))?;
                            all.push(copy.clone());
                            Ok(ActionItem {
                                updated: Some(current),
                                created: vec![copy],
                                snapshots: Vec::new(),
                            })
                        }
                        _ => unreachable!("action validated"),
                    }
                }
                .await;

                match result {
                    Ok(item) => {
                        for snapshot in item.snapshots {
                            push_unique_snapshot(&mut snapshots, snapshot);
                        }
                        if let Some(updated) = &item.updated {
                            if action != "duplicate" {
                                updated_uuids.push(updated.uuid);
                            }
                        }
                        for created in &item.created {
                            created_uuids.push(created.uuid);
                        }
                    }
                    Err(err) => {
                        errors.push(err);
                        if request.atomic {
                            break;
                        }
                    }
                }
            }

            if request.atomic && !errors.is_empty() {
                return Ok((Vec::new(), Vec::new(), errors, matched, Vec::new()));
            }
            record_undo(conn, &profile, action, &ctx, &snapshots, &created_uuids).await?;
            Ok((
                updated_uuids,
                created_uuids,
                errors,
                matched,
                nag_candidates,
            ))
        }
        .await;

    let (updated_uuids, created_uuids, errors, matched, nag_candidates) = match outcome {
        Ok(outcome) => outcome,
        Err(err) => {
            db::rollback(conn).await;
            return Err(err);
        }
    };

    if request.atomic && !errors.is_empty() {
        db::rollback(conn).await;
        let fields = errors
            .into_iter()
            .map(|e| taskpacifist_api::FieldError {
                pointer: e.identifier,
                parameter: None,
                code: e.code,
                detail: e.detail,
            })
            .collect();
        return Err(ApiError::validation(
            "one or more tasks could not be updated; no changes were applied",
            fields,
        ));
    }

    if let Err(err) = db::commit(conn).await {
        db::rollback(conn).await;
        return Err(err);
    }

    if matches!(action, "complete" | "start") && !nag_candidates.is_empty() {
        let all_tasks = db::load_tasks(conn, &profile).await?;
        maybe_nag(&snapshot.values, &nag_candidates, &all_tasks, &ctx);
    }
    let tasks = api_tasks_for_uuids(
        conn,
        &profile,
        &updated_uuids,
        &ctx,
        &urgency_config(&snapshot.values),
    )
    .await?;
    let created = api_tasks_for_uuids(
        conn,
        &profile,
        &created_uuids,
        &ctx,
        &urgency_config(&snapshot.values),
    )
    .await?;
    let applied = if request.atomic {
        matched
    } else {
        matched - errors.len() as i64
    };
    Ok(json_response(
        StatusCode::OK,
        &TaskActionResult {
            matched,
            applied,
            tasks,
            created,
            errors,
        },
        None,
    ))
}

async fn duplicate_task(
    State(state): State<crate::state::AppState>,
    Path(identifier): Path<String>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    let profile = state.authenticate(&headers)?;
    let pairs = query_pairs(raw)?;
    let rc_pairs = parse_rc_overrides(&pairs);
    let guard = state.db.lock().await;
    let conn: &Connection = &guard;
    let (snapshot, ctx) = load_config_and_ctx(&state, conn, &headers, &profile, &rc_pairs).await?;
    let now_string = format_utc(ctx.now);
    let hook_engine = Hooks::from_request(&state, &headers, &snapshot.values, "duplicate");

    db::begin(conn).await?;
    let result: Result<DomainTask, ApiError> = async {
        let all = db::load_tasks(conn, &profile).await?;
        let idx = db::resolve_identifier(&all, &identifier)?;
        let source = &all[idx];
        let id = db::allocate_task_id(conn, &profile).await?;
        let mut copy = duplicate_domain(source, id, &now_string);
        reconcile_wait_status(&mut copy, &ctx)?;
        hook_engine.on_add(&mut copy).await?;
        db::insert_task(conn, &profile, &copy).await?;
        record_undo(conn, &profile, "duplicate", &ctx, &[], &[copy.uuid]).await?;
        Ok(copy)
    }
    .await;

    let copy = match result {
        Ok(copy) => {
            db::commit(conn).await?;
            copy
        }
        Err(err) => {
            db::rollback(conn).await;
            return Err(err);
        }
    };
    let api_task = api_task_after_write(
        conn,
        &profile,
        copy.uuid,
        &ctx,
        &urgency_config(&snapshot.values),
    )
    .await?;
    let mut response = json_response(StatusCode::CREATED, &api_task, Some(&task_etag(&copy)));
    if let Ok(location) = header::HeaderValue::from_str(&format!("/api/v1/tasks/{}", copy.uuid)) {
        response.headers_mut().insert(header::LOCATION, location);
    }
    Ok(response)
}

async fn purge_task(
    State(state): State<crate::state::AppState>,
    Path(identifier): Path<String>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    let profile = state.authenticate(&headers)?;
    let pairs = query_pairs(raw)?;
    let rc_pairs = parse_rc_overrides(&pairs);
    let guard = state.db.lock().await;
    let conn: &Connection = &guard;
    let (snapshot, ctx) = load_config_and_ctx(&state, conn, &headers, &profile, &rc_pairs).await?;
    let cascade = recurrence_cascade_enabled(&headers, &snapshot.values);

    db::begin(conn).await?;
    let result: Result<(), ApiError> = async {
        let mut all = db::load_tasks(conn, &profile).await?;
        let idx = db::resolve_identifier(&all, &identifier)?;
        let task = all[idx].clone();
        let etag = task_etag(&task);
        check_if_match(&headers, &etag, true)?;
        let mut snapshots = Vec::new();
        let mut touched = HashSet::new();
        purge_task_with_cascade(
            conn,
            &profile,
            &mut all,
            idx,
            cascade,
            &mut snapshots,
            &mut touched,
        )
        .await?;
        record_undo(conn, &profile, "purge", &ctx, &snapshots, &[]).await?;
        Ok(())
    }
    .await;
    match result {
        Ok(()) => {
            db::commit(conn).await?;
        }
        Err(err) => {
            db::rollback(conn).await;
            return Err(err);
        }
    }
    Ok(empty_response(StatusCode::NO_CONTENT, &[]))
}

async fn add_annotation(
    State(state): State<crate::state::AppState>,
    Path(identifier): Path<String>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let profile = state.authenticate(&headers)?;
    let pairs = query_pairs(raw)?;
    let rc_pairs = parse_rc_overrides(&pairs);
    let input: taskpacifist_api::AnnotationInput = parse_json(&body)?;
    if input.description.trim().is_empty() {
        return Err(ApiError::validation_field(
            "description",
            "required",
            "annotation description must not be empty",
        ));
    }
    let guard = state.db.lock().await;
    let conn: &Connection = &guard;
    let (snapshot, ctx) = load_config_and_ctx(&state, conn, &headers, &profile, &rc_pairs).await?;
    let cascade = recurrence_cascade_enabled(&headers, &snapshot.values);
    let hook_engine = Hooks::from_request(&state, &headers, &snapshot.values, "annotate");
    let modification = TaskModification {
        add_annotations: Some(vec![taskpacifist_api::AnnotationInput {
            description: input.description.trim().to_string(),
            entry: input.entry.clone(),
        }]),
        ..Default::default()
    };

    db::begin(conn).await?;
    let result: Result<DomainTask, ApiError> = async {
        let mut all = db::load_tasks(conn, &profile).await?;
        let idx = db::resolve_identifier(&all, &identifier)?;
        let snapshot = all[idx].clone();
        let etag = task_etag(&snapshot);
        check_if_match(&headers, &etag, false)?;
        let now = format_utc(ctx.now);
        let mut snapshots = Vec::new();
        let mut touched = HashSet::new();
        let task = modify_task_with_cascade(
            conn,
            &profile,
            &mut all,
            idx,
            &modification,
            cascade,
            &ctx,
            &now,
            &mut snapshots,
            &mut touched,
            &hook_engine,
        )
        .await?;
        record_undo(conn, &profile, "annotate", &ctx, &snapshots, &[]).await?;
        Ok(task)
    }
    .await;
    let task = match result {
        Ok(task) => {
            db::commit(conn).await?;
            task
        }
        Err(err) => {
            db::rollback(conn).await;
            return Err(err);
        }
    };
    let api_task = api_task_after_write(
        conn,
        &profile,
        task.uuid,
        &ctx,
        &urgency_config(&snapshot.values),
    )
    .await?;
    Ok(json_response(
        StatusCode::CREATED,
        &api_task,
        Some(&task_etag(&task)),
    ))
}

async fn remove_annotation(
    State(state): State<crate::state::AppState>,
    Path((identifier, index)): Path<(String, usize)>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    let profile = state.authenticate(&headers)?;
    let pairs = query_pairs(raw)?;
    let rc_pairs = parse_rc_overrides(&pairs);
    let guard = state.db.lock().await;
    let conn: &Connection = &guard;
    let (snapshot, ctx) = load_config_and_ctx(&state, conn, &headers, &profile, &rc_pairs).await?;
    let hook_engine = Hooks::from_request(&state, &headers, &snapshot.values, "denotate");

    db::begin(conn).await?;
    let result: Result<DomainTask, ApiError> = async {
        let all = db::load_tasks(conn, &profile).await?;
        let idx = db::resolve_identifier(&all, &identifier)?;
        let snapshot = all[idx].clone();
        let mut task = snapshot.clone();
        let etag = task_etag(&task);
        check_if_match(&headers, &etag, true)?;
        if index >= task.annotations.len() {
            return Err(ApiError::not_found("annotation index out of range"));
        }
        task.annotations.remove(index);
        task.modified = format_utc(ctx.now);
        task.revision += 1;
        hook_engine.on_modify(&snapshot, &mut task).await?;
        db::update_task(conn, &profile, &task).await?;
        record_undo(conn, &profile, "denotate", &ctx, &[snapshot], &[]).await?;
        Ok(task)
    }
    .await;
    let task = match result {
        Ok(task) => {
            db::commit(conn).await?;
            task
        }
        Err(err) => {
            db::rollback(conn).await;
            return Err(err);
        }
    };
    let api_task = api_task_after_write(
        conn,
        &profile,
        task.uuid,
        &ctx,
        &urgency_config(&snapshot.values),
    )
    .await?;
    Ok(json_response(
        StatusCode::OK,
        &api_task,
        Some(&task_etag(&task)),
    ))
}

fn operation_from_stored(stored: &db::StoredOperation) -> Operation {
    let payload: db::UndoPayload = serde_json::from_str(&stored.payload).unwrap_or_default();
    let count = payload.snapshots.len() + payload.created.len();
    Operation {
        id: stored.id.clone(),
        command: stored.command.clone(),
        timestamp: stored.timestamp.clone(),
        summary: Some(format!(
            "{} ({} task{})",
            stored.command,
            count,
            if count == 1 { "" } else { "s" }
        )),
        affected_count: Some(count as i64),
    }
}

async fn list_undo(
    State(state): State<crate::state::AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let profile = state.authenticate(&headers)?;
    let guard = state.db.lock().await;
    let conn: &Connection = &guard;
    let stored = db::list_operations(conn, &profile).await?;
    let operations: Vec<Operation> = stored.iter().map(operation_from_stored).collect();
    let can_undo = !operations.is_empty();
    Ok(json_response(
        StatusCode::OK,
        &UndoStack {
            operations,
            can_undo,
        },
        None,
    ))
}

async fn perform_undo(
    State(state): State<crate::state::AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let profile = state.authenticate(&headers)?;
    let request: UndoRequest = if body.is_empty() {
        UndoRequest::default()
    } else {
        parse_json(&body)?
    };
    let guard = state.db.lock().await;
    let conn: &Connection = &guard;
    let (snapshot, ctx) = load_config_and_ctx(&state, conn, &headers, &profile, &[]).await?;

    db::begin(conn).await?;
    let result: Result<(Operation, Vec<Uuid>), ApiError> = async {
        let stored = db::load_operation(conn, &profile, request.operation_id.as_deref())
            .await?
            .ok_or_else(|| ApiError::not_found("no operation available to undo"))?;
        let operation = operation_from_stored(&stored);
        let payload: db::UndoPayload = serde_json::from_str(&stored.payload)?;
        for uuid in &payload.created {
            db::purge_task(conn, &profile, *uuid).await?;
        }
        let mut restored = Vec::new();
        for task in &payload.snapshots {
            db::restore_task(conn, &profile, task).await?;
            restored.push(task.uuid);
        }
        db::delete_operation(conn, &profile, &stored.id).await?;
        Ok((operation, restored))
    }
    .await;

    let (reverted, restored) = match result {
        Ok(outcome) => {
            db::commit(conn).await?;
            outcome
        }
        Err(err) => {
            db::rollback(conn).await;
            return Err(err);
        }
    };
    let tasks = api_tasks_for_uuids(
        conn,
        &profile,
        &restored,
        &ctx,
        &urgency_config(&snapshot.values),
    )
    .await?;
    Ok(json_response(
        StatusCode::OK,
        &UndoResult {
            reverted,
            tasks,
            created: Vec::new(),
        },
        None,
    ))
}

async fn get_stats(
    State(state): State<crate::state::AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let profile = state.authenticate(&headers)?;
    let guard = state.db.lock().await;
    let conn: &Connection = &guard;
    let (snapshot, ctx) = load_config_and_ctx(&state, conn, &headers, &profile, &[]).await?;
    let mut all = db::load_tasks(conn, &profile).await?;
    taskpacifist_core::refresh_waiting(&mut all, ctx.now);
    let urgency = urgency_config(&snapshot.values);
    let computed = compute_all_with_config(&all, &ctx, &urgency);
    let today = ctx.local_now().date_naive();
    let week_ago = ctx.now - chrono::Duration::days(7);

    let mut stats = StatsResponse {
        total: all.len() as i64,
        pending: 0,
        waiting: 0,
        completed: 0,
        deleted: 0,
        recurring: 0,
        overdue: 0,
        due_today: 0,
        completed_today: 0,
        completed_week: 0,
        oldest_pending: None,
        newest_pending: None,
    };
    for task in &all {
        match task.status {
            TaskStatus::Pending => {
                stats.pending += 1;
                if stats
                    .oldest_pending
                    .as_deref()
                    .map(|old| task.entry.as_str() < old)
                    .unwrap_or(true)
                {
                    stats.oldest_pending = Some(task.entry.clone());
                }
                if stats
                    .newest_pending
                    .as_deref()
                    .map(|new| task.entry.as_str() > new)
                    .unwrap_or(true)
                {
                    stats.newest_pending = Some(task.entry.clone());
                }
            }
            TaskStatus::Waiting => stats.waiting += 1,
            TaskStatus::Completed => {
                stats.completed += 1;
                if let Some(end) = task.end.as_deref() {
                    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(end) {
                        let dt = dt.with_timezone(&chrono::Utc);
                        if dt.with_timezone(&ctx.tz).date_naive() == today {
                            stats.completed_today += 1;
                        }
                        if dt >= week_ago {
                            stats.completed_week += 1;
                        }
                    }
                }
            }
            TaskStatus::Deleted => stats.deleted += 1,
            TaskStatus::Recurring => stats.recurring += 1,
        }
        if task.is_open() {
            if let Some(c) = computed.get(&task.uuid) {
                if c.virtual_tags.iter().any(|t| t == "OVERDUE") {
                    stats.overdue += 1;
                }
                if c.virtual_tags
                    .iter()
                    .any(|t| t == "DUETODAY" || t == "TODAY")
                {
                    stats.due_today += 1;
                }
            }
        }
    }
    Ok(json_response(StatusCode::OK, &stats, None))
}

async fn get_summary(
    State(state): State<crate::state::AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let profile = state.authenticate(&headers)?;
    let guard = state.db.lock().await;
    let conn: &Connection = &guard;
    let all = db::load_tasks(conn, &profile).await?;
    let mut projects: BTreeMap<String, i64> = BTreeMap::new();
    let mut priorities: BTreeMap<String, i64> = BTreeMap::new();
    let mut tags: BTreeMap<String, i64> = BTreeMap::new();
    let mut pending = 0i64;
    let mut completed = 0i64;
    for task in &all {
        match task.status {
            TaskStatus::Pending | TaskStatus::Waiting | TaskStatus::Recurring => pending += 1,
            TaskStatus::Completed => completed += 1,
            TaskStatus::Deleted => {}
        }
        if task.status == TaskStatus::Deleted {
            continue;
        }
        if let Some(project) = task.project.as_ref().filter(|p| !p.is_empty()) {
            *projects.entry(project.clone()).or_default() += 1;
        }
        if let Some(priority) = task.priority.as_ref().filter(|p| !p.is_empty()) {
            *priorities.entry(priority.clone()).or_default() += 1;
        }
        for tag in &task.tags {
            *tags.entry(tag.clone()).or_default() += 1;
        }
    }
    let buckets = |map: BTreeMap<String, i64>| -> Vec<SummaryBucket> {
        let mut items: Vec<SummaryBucket> = map
            .into_iter()
            .map(|(name, count)| SummaryBucket { name, count })
            .collect();
        items.sort_by(|a, b| b.count.cmp(&a.count).then(a.name.cmp(&b.name)));
        items
    };
    Ok(json_response(
        StatusCode::OK,
        &SummaryResponse {
            total: all.len() as i64,
            pending,
            completed,
            projects: buckets(projects),
            priorities: buckets(priorities),
            tags: buckets(tags),
        },
        None,
    ))
}

async fn analytics_tasks(
    state: &crate::state::AppState,
    conn: &Connection,
    headers: &HeaderMap,
    profile: &str,
    filter: Option<&str>,
    rc_pairs: &[(String, String)],
) -> Result<(Vec<DomainTask>, TimeContext, ConfigSnapshot), ApiError> {
    let (snapshot, ctx) = load_config_and_ctx(state, conn, headers, profile, rc_pairs).await?;
    let mut tasks = db::load_tasks(conn, profile).await?;
    if let Some(raw) = filter.map(str::trim).filter(|f| !f.is_empty()) {
        let expr = parse_filter(raw)
            .map_err(|e| ApiError::validation_field("filter", "invalid_filter", e))?;
        let computed = compute_all_with_config(&tasks, &ctx, &urgency_config(&snapshot.values));
        let case_sensitive = search_case_sensitive(&snapshot.values);
        tasks.retain(|task| {
            computed
                .get(&task.uuid)
                .map(|c| eval_filter_with_case(&expr, task, c, &ctx, case_sensitive))
                .unwrap_or(false)
        });
    }
    Ok((tasks, ctx, snapshot))
}

fn week_start_date(mut date: chrono::NaiveDate, weekstart: &str) -> chrono::NaiveDate {
    use chrono::Datelike;
    let offset = if weekstart.eq_ignore_ascii_case("monday") {
        date.weekday().num_days_from_monday() as i64
    } else {
        date.weekday().num_days_from_sunday() as i64
    };
    date -= chrono::Duration::days(offset);
    date
}

fn quantize_local_date(
    date: chrono::NaiveDate,
    period: &str,
    weekstart: &str,
) -> chrono::NaiveDate {
    use chrono::Datelike;
    match period {
        "daily" => date,
        "weekly" => week_start_date(date, weekstart),
        "monthly" => chrono::NaiveDate::from_ymd_opt(date.year(), date.month(), 1).unwrap_or(date),
        "annual" => chrono::NaiveDate::from_ymd_opt(date.year(), 1, 1).unwrap_or(date),
        _ => date,
    }
}

fn period_key(date: chrono::NaiveDate, period: &str, weekstart: &str) -> String {
    let date = quantize_local_date(date, period, weekstart);
    match period {
        "monthly" => date.format("%Y-%m").to_string(),
        "annual" => date.format("%Y").to_string(),
        _ => date.format("%Y-%m-%d").to_string(),
    }
}

fn task_local_date(raw: &str, ctx: &TimeContext) -> Option<chrono::NaiveDate> {
    use chrono::Datelike;
    let dt = chrono::DateTime::parse_from_rfc3339(raw).ok()?;
    let local = dt.with_timezone(&ctx.tz);
    chrono::NaiveDate::from_ymd_opt(local.year(), local.month(), local.day())
}

fn validate_period(period: &str) -> Result<(), ApiError> {
    if matches!(period, "daily" | "weekly" | "monthly" | "annual") {
        Ok(())
    } else {
        Err(ApiError::validation_field(
            "period",
            "invalid_period",
            "period must be daily, weekly, monthly or annual",
        ))
    }
}

async fn get_history(
    State(state): State<crate::state::AppState>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    let profile = state.authenticate(&headers)?;
    let pairs = query_pairs(raw)?;
    let period = param(&pairs, "period").map(str::to_string);
    if let Some(period) = &period {
        validate_period(period)?;
    }
    let filter = param(&pairs, "filter");
    let guard = state.db.lock().await;
    let conn: &Connection = &guard;
    let all = db::load_tasks(conn, &profile).await?;
    let mut months: BTreeMap<String, (i64, i64)> = BTreeMap::new();
    for task in &all {
        if let Ok(entry) = chrono::DateTime::parse_from_rfc3339(&task.entry) {
            months
                .entry(entry.format("%Y-%m").to_string())
                .or_default()
                .1 += 1;
        }
        if task.status == TaskStatus::Completed {
            if let Some(end) = task.end.as_deref() {
                if let Ok(end) = chrono::DateTime::parse_from_rfc3339(end) {
                    months.entry(end.format("%Y-%m").to_string()).or_default().0 += 1;
                }
            }
        }
    }
    let months = months
        .into_iter()
        .map(|(month, (completed, created))| HistoryMonth {
            month,
            completed,
            created,
        })
        .collect();

    let mut buckets = Vec::new();
    if let Some(period) = &period {
        let rc_pairs = parse_rc_overrides(&pairs);
        let (tasks, ctx, snapshot) =
            analytics_tasks(&state, conn, &headers, &profile, filter, &rc_pairs).await?;
        let weekstart = snapshot
            .values
            .get("weekstart")
            .cloned()
            .unwrap_or_else(|| "sunday".to_string());
        let mut groups: BTreeMap<String, (i64, i64, i64)> = BTreeMap::new();
        for task in &tasks {
            if let Some(entry) = task_local_date(&task.entry, &ctx) {
                let key = period_key(entry, period, &weekstart);
                let group = groups.entry(key).or_default();
                if task.status != TaskStatus::Recurring {
                    group.0 += 1;
                }
            }
            if matches!(task.status, TaskStatus::Completed | TaskStatus::Deleted) {
                if let Some(end_raw) = task.end.as_deref() {
                    if let Some(end) = task_local_date(end_raw, &ctx) {
                        let key = period_key(end, period, &weekstart);
                        let group = groups.entry(key).or_default();
                        if task.status == TaskStatus::Deleted {
                            group.2 += 1;
                        } else {
                            group.1 += 1;
                        }
                    }
                }
            }
        }
        for (key, (added, completed, deleted)) in groups {
            buckets.push(HistoryBucket {
                period: key,
                added,
                completed,
                deleted,
                net: added - completed - deleted,
            });
        }
    }
    Ok(json_response(
        StatusCode::OK,
        &HistoryResponse {
            months,
            buckets,
            period,
        },
        None,
    ))
}

async fn idempotency_middleware(
    State(state): State<crate::state::AppState>,
    request: Request,
    next: Next,
) -> Response {
    use std::hash::{Hash, Hasher};

    let method = request.method().clone();
    if !matches!(method.as_str(), "POST" | "PATCH" | "PUT" | "DELETE") {
        return next.run(request).await;
    }
    let key = request
        .headers()
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string);
    let Some(key) = key else {
        return next.run(request).await;
    };
    let profile = match state.authenticate(request.headers()) {
        Ok(profile) => profile,
        Err(_) => return next.run(request).await,
    };
    let (parts, body) = request.into_parts();
    let bytes = match axum::body::to_bytes(body, 16 * 1024 * 1024).await {
        Ok(bytes) => bytes,
        Err(_) => return ApiError::bad_request("request body could not be read").into_response(),
    };
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    method.as_str().hash(&mut hasher);
    parts.uri.path().hash(&mut hasher);
    bytes.as_ref().hash(&mut hasher);
    let request_hash = format!("{:016x}", hasher.finish());

    {
        let guard = state.db.lock().await;
        match db::get_idempotency(&guard, &profile, &key).await {
            Ok(Some(record)) => {
                if record.request_hash != request_hash {
                    return ApiError::new(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "idempotency_key_reused",
                        "Idempotency Key Reused",
                        "this Idempotency-Key was already used with a different request",
                    )
                    .into_response();
                }
                let status = StatusCode::from_u16(record.status)
                    .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
                let mut builder = Response::builder()
                    .status(status)
                    .header("idempotent-replayed", "true");
                if let Some(content_type) = record.content_type {
                    builder = builder.header(header::CONTENT_TYPE, content_type);
                }
                return builder
                    .body(Body::from(record.response_body))
                    .unwrap_or_else(|_| {
                        ApiError::internal("failed to rebuild response").into_response()
                    });
            }
            Ok(None) => {}
            Err(err) => return err.into_response(),
        }
    }

    let request = Request::from_parts(parts, Body::from(bytes));
    let response = next.run(request).await;
    let (parts, body) = response.into_parts();
    let bytes = match axum::body::to_bytes(body, 16 * 1024 * 1024).await {
        Ok(bytes) => bytes,
        Err(_) => return Response::from_parts(parts, Body::empty()),
    };
    if parts.status.is_success() {
        let content_type = parts
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let created_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let body_text = String::from_utf8_lossy(&bytes);
        let guard = state.db.lock().await;
        if let Err(err) = db::save_idempotency(
            &guard,
            &profile,
            &key,
            &request_hash,
            parts.status.as_u16(),
            content_type.as_deref(),
            &body_text,
            &created_at,
        )
        .await
        {
            tracing::error!(error = ?err, "failed to store idempotency response");
        }
    }
    Response::from_parts(parts, Body::from(bytes))
}

async fn get_timesheet(
    State(state): State<crate::state::AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    use chrono::Datelike;

    let profile = state.authenticate(&headers)?;
    let guard = state.db.lock().await;
    let conn: &Connection = &guard;
    let (_snapshot, ctx) = load_config_and_ctx(&state, conn, &headers, &profile, &[]).await?;
    let all = db::load_tasks(conn, &profile).await?;
    let mut by_day: BTreeMap<String, Vec<TimesheetEntry>> = BTreeMap::new();
    for task in &all {
        if task.status != TaskStatus::Completed {
            continue;
        }
        let Some(end) = task.end.as_deref() else {
            continue;
        };
        let Ok(end_dt) = chrono::DateTime::parse_from_rfc3339(end) else {
            continue;
        };
        let local = end_dt.with_timezone(&ctx.tz);
        let date = format!(
            "{:04}-{:02}-{:02}",
            local.year(),
            local.month(),
            local.day()
        );
        by_day.entry(date).or_default().push(TimesheetEntry {
            id: task.id,
            uuid: task.uuid.to_string(),
            description: task.description.clone(),
            project: task.project.clone(),
            completed_at: end.to_string(),
        });
    }
    let days = by_day
        .into_iter()
        .rev()
        .map(|(date, mut entries)| {
            entries.sort_by_key(|e| e.id);
            TimesheetDay { date, entries }
        })
        .collect();
    Ok(json_response(
        StatusCode::OK,
        &TimesheetResponse { days },
        None,
    ))
}

async fn get_calendar(
    State(state): State<crate::state::AppState>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    use chrono::{Datelike, Duration, NaiveDate};

    let profile = state.authenticate(&headers)?;
    let pairs = query_pairs(raw)?;
    let guard = state.db.lock().await;
    let conn: &Connection = &guard;
    let (_snapshot, ctx) = load_config_and_ctx(&state, conn, &headers, &profile, &[]).await?;
    let month = match param(&pairs, "month") {
        Some(m) => m.to_string(),
        None => {
            let now = ctx.local_now();
            format!("{:04}-{:02}", now.year(), now.month())
        }
    };
    let first = NaiveDate::parse_from_str(&format!("{month}-01"), "%Y-%m-%d").map_err(|_| {
        ApiError::validation_field("month", "invalid_month", "month must be formatted YYYY-MM")
    })?;
    let next = if first.month() == 12 {
        NaiveDate::from_ymd_opt(first.year() + 1, 1, 1)
    } else {
        NaiveDate::from_ymd_opt(first.year(), first.month() + 1, 1)
    }
    .ok_or_else(|| ApiError::internal("month arithmetic failed"))?;
    let last = next - Duration::days(1);
    let all = db::load_tasks(conn, &profile).await?;
    let mut days = Vec::new();
    let mut day = first;
    while day <= last {
        let mut due_count = 0i64;
        let mut pending_count = 0i64;
        for task in &all {
            if task.status == TaskStatus::Deleted {
                continue;
            }
            let Some(due) = task.due.as_deref() else {
                continue;
            };
            let Ok(dt) = chrono::DateTime::parse_from_rfc3339(due) else {
                continue;
            };
            if dt.with_timezone(&ctx.tz).date_naive() == day {
                due_count += 1;
                if task.is_open() {
                    pending_count += 1;
                }
            }
        }
        days.push(CalendarDay {
            date: day.format("%Y-%m-%d").to_string(),
            due: due_count,
            pending: pending_count,
        });
        day += Duration::days(1);
    }
    Ok(json_response(
        StatusCode::OK,
        &CalendarResponse { month, days },
        None,
    ))
}

fn prev_period_date(date: chrono::NaiveDate, period: &str) -> chrono::NaiveDate {
    use chrono::Datelike;
    match period {
        "daily" => date - chrono::Duration::days(1),
        "weekly" => date - chrono::Duration::days(7),
        "monthly" => {
            if date.month() == 1 {
                chrono::NaiveDate::from_ymd_opt(date.year() - 1, 12, 1).unwrap_or(date)
            } else {
                chrono::NaiveDate::from_ymd_opt(date.year(), date.month() - 1, 1).unwrap_or(date)
            }
        }
        "annual" => chrono::NaiveDate::from_ymd_opt(date.year() - 1, 1, 1).unwrap_or(date),
        _ => date - chrono::Duration::days(1),
    }
}

fn period_index(
    date: chrono::NaiveDate,
    bars: &[chrono::NaiveDate],
    period: &str,
    weekstart: &str,
) -> Option<i64> {
    let quantized = quantize_local_date(date, period, weekstart);
    let first = *bars.first()?;
    if quantized < first {
        return Some(-1);
    }
    match bars.binary_search(&quantized) {
        Ok(idx) => Some(idx as i64),
        Err(idx) if idx >= bars.len() => Some(bars.len() as i64),
        Err(_) => None,
    }
}

async fn get_burndown(
    State(state): State<crate::state::AppState>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    let profile = state.authenticate(&headers)?;
    let pairs = query_pairs(raw)?;
    let period = param(&pairs, "period")
        .unwrap_or("daily")
        .to_ascii_lowercase();
    validate_period(&period)?;
    let filter = param(&pairs, "filter");
    let guard = state.db.lock().await;
    let conn: &Connection = &guard;
    let rc_pairs = parse_rc_overrides(&pairs);
    let (tasks, ctx, snapshot) =
        analytics_tasks(&state, conn, &headers, &profile, filter, &rc_pairs).await?;
    let weekstart = snapshot
        .values
        .get("weekstart")
        .cloned()
        .unwrap_or_else(|| "sunday".to_string());
    let cumulative = match param(&pairs, "cumulative") {
        Some(value) => crate::config::parse_config_bool(value),
        None => snapshot
            .values
            .get("burndown.cumulative")
            .map(|v| crate::config::parse_config_bool(v))
            .unwrap_or(true),
    };
    let width = snapshot
        .values
        .get("defaultwidth")
        .and_then(|v| v.trim().parse::<i64>().ok())
        .unwrap_or(80);
    let bars_count = ((width - 15) / 3).clamp(1, 60) as usize;
    let today = ctx.now.with_timezone(&ctx.tz).date_naive();
    let current_start = quantize_local_date(today, &period, &weekstart);
    let mut bars = vec![current_start];
    for _ in 1..bars_count {
        let prev = prev_period_date(*bars.last().unwrap_or(&current_start), &period);
        bars.push(prev);
    }
    bars.reverse();

    let mut pending = vec![0i64; bars.len()];
    let mut started = vec![0i64; bars.len()];
    let mut done = vec![0i64; bars.len()];
    for task in &tasks {
        if matches!(task.status, TaskStatus::Deleted | TaskStatus::Recurring) {
            continue;
        }
        let Some(entry_date) = task_local_date(&task.entry, &ctx) else {
            continue;
        };
        let Some(entry_idx) = period_index(entry_date, &bars, &period, &weekstart) else {
            continue;
        };
        if task.is_open() {
            let from = entry_idx.max(0) as usize;
            if from < bars.len() {
                for slot in pending.iter_mut().skip(from) {
                    *slot += 1;
                }
            }
            if let Some(start_raw) = task.start.as_deref() {
                if let Some(start_date) = task_local_date(start_raw, &ctx) {
                    if let Some(start_idx) = period_index(start_date, &bars, &period, &weekstart) {
                        let from = entry_idx.max(start_idx).max(0) as usize;
                        for idx in from..bars.len() {
                            pending[idx] -= 1;
                            started[idx] += 1;
                        }
                    }
                }
            }
        } else if task.status == TaskStatus::Completed {
            let end_idx = task
                .end
                .as_deref()
                .and_then(|raw| task_local_date(raw, &ctx))
                .and_then(|date| period_index(date, &bars, &period, &weekstart))
                .unwrap_or(bars.len() as i64);
            let from = entry_idx.max(0) as usize;
            let until = end_idx.max(0).min(bars.len() as i64) as usize;
            for idx in from..until {
                pending[idx] += 1;
            }
            if cumulative {
                let from = entry_idx.max(end_idx).max(0) as usize;
                for idx in from..bars.len() {
                    done[idx] += 1;
                }
            } else if end_idx >= 0 && (end_idx as usize) < bars.len() {
                done[end_idx as usize] += 1;
            }
        }
    }
    let points = bars
        .iter()
        .enumerate()
        .map(|(idx, date)| BurndownPoint {
            date: period_key(*date, &period, &weekstart),
            pending: pending[idx].max(0),
            started: started[idx].max(0),
            completed: done[idx].max(0),
        })
        .collect();
    Ok(json_response(
        StatusCode::OK,
        &BurndownResponse {
            points,
            period: Some(period),
            cumulative: Some(cumulative),
        },
        None,
    ))
}
