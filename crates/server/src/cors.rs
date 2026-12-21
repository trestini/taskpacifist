use std::time::Duration;

use axum::http::{HeaderName, HeaderValue, Method, header};
use tower_http::cors::{AllowOrigin, CorsLayer};

const REQUEST_HEADERS: [HeaderName; 13] = [
    header::AUTHORIZATION,
    header::CONTENT_TYPE,
    header::ACCEPT,
    header::ACCEPT_LANGUAGE,
    HeaderName::from_static("if-match"),
    HeaderName::from_static("idempotency-key"),
    HeaderName::from_static("x-request-id"),
    HeaderName::from_static("x-time-zone"),
    HeaderName::from_static("x-recurrence-confirmation"),
    HeaderName::from_static("x-taskpacifist-hook-session"),
    HeaderName::from_static("x-taskpacifist-hook-command"),
    HeaderName::from_static("x-taskpacifist-hook-args"),
    HeaderName::from_static("x-taskpacifist-hook-rc"),
];

const RESPONSE_HEADERS: [HeaderName; 7] = [
    HeaderName::from_static("x-request-id"),
    HeaderName::from_static("x-ratelimit-limit"),
    HeaderName::from_static("x-ratelimit-remaining"),
    HeaderName::from_static("retry-after"),
    HeaderName::from_static("etag"),
    HeaderName::from_static("location"),
    HeaderName::from_static("x-taskpacifist-hook-feedback"),
];

pub fn cors_layer(configured: Option<&str>) -> Option<CorsLayer> {
    let configured = configured?.trim();
    if configured.is_empty() {
        return None;
    }
    let parts: Vec<&str> = configured
        .split(',')
        .map(str::trim)
        .filter(|origin| !origin.is_empty())
        .collect();
    if parts.is_empty() {
        return None;
    }
    let allow_origin = if parts.iter().any(|origin| *origin == "*") {
        AllowOrigin::any()
    } else {
        let mut origins = Vec::new();
        for origin in parts {
            match HeaderValue::from_str(origin) {
                Ok(value) => origins.push(value),
                Err(_) => tracing::warn!(origin, "ignoring invalid CORS origin"),
            }
        }
        if origins.is_empty() {
            return None;
        }
        AllowOrigin::list(origins)
    };
    let query = Method::from_bytes(b"QUERY").expect("QUERY is a valid HTTP method");
    Some(
        CorsLayer::new()
            .allow_origin(allow_origin)
            .allow_methods([
                Method::GET,
                Method::POST,
                Method::PUT,
                Method::PATCH,
                Method::DELETE,
                Method::OPTIONS,
                Method::HEAD,
                query,
            ])
            .allow_headers(REQUEST_HEADERS)
            .expose_headers(RESPONSE_HEADERS)
            .max_age(Duration::from_secs(600)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_or_unset_origin_disables_cors() {
        assert!(cors_layer(None).is_none());
        assert!(cors_layer(Some("")).is_none());
        assert!(cors_layer(Some("  ,  ")).is_none());
    }

    #[test]
    fn wildcard_and_lists_build_layers() {
        assert!(cors_layer(Some("*")).is_some());
        assert!(cors_layer(Some("https://one.example,https://two.example")).is_some());
        assert!(cors_layer(Some("https://one.example, *")).is_some());
    }
}
