use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::CliError;

pub struct ApiClient {
    base: String,
    token: Option<String>,
    timezone: Option<String>,
    http: reqwest::Client,
}

pub struct ApiResponse {
    pub status: reqwest::StatusCode,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

fn api_error(status: reqwest::StatusCode, body: &[u8]) -> CliError {
    let value: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let detail = value
        .get("detail")
        .and_then(|v| v.as_str())
        .or_else(|| value.get("title").and_then(|v| v.as_str()))
        .unwrap_or("request failed");
    let code = value.get("code").and_then(|v| v.as_str());
    let mut message = format!("{}: {}", status.as_u16(), detail);
    if let Some(code) = code {
        message.push_str(&format!(" [{code}]"));
    }
    if let Some(errors) = value.get("errors").and_then(|v| v.as_array()) {
        for error in errors {
            if let Some(detail) = error.get("detail").and_then(|v| v.as_str()) {
                message.push_str(&format!("; {detail}"));
            }
        }
    }
    CliError::new(message)
}

impl ApiClient {
    pub fn from_env() -> Result<Self, CliError> {
        let raw = std::env::var("TASKPACIFIST_URL")
            .unwrap_or_else(|_| "http://127.0.0.1:8080".to_string());
        let trimmed = raw.trim().trim_end_matches('/');
        let base = if trimmed.ends_with("/v1") {
            trimmed.to_string()
        } else {
            format!("{trimmed}/v1")
        };
        let token = std::env::var("TASKPACIFIST_TOKEN")
            .ok()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        let timezone = iana_time_zone::get_timezone().ok();
        let http = reqwest::Client::builder()
            .build()
            .map_err(|e| CliError::new(format!("failed to build HTTP client: {e}")))?;
        Ok(Self {
            base,
            token,
            timezone,
            http,
        })
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    pub async fn request(
        &self,
        method: &str,
        path: &str,
        query: &[(&str, String)],
        body: Option<&Value>,
        headers: &[(&str, String)],
        accept: Option<&str>,
    ) -> Result<ApiResponse, CliError> {
        let raw_url = format!("{}{}", self.base, path);
        let mut url = reqwest::Url::parse(&raw_url)
            .map_err(|e| CliError::new(format!("invalid server URL '{raw_url}': {e}")))?;
        if !query.is_empty() {
            let mut pairs = url.query_pairs_mut();
            for (key, value) in query {
                pairs.append_pair(key, value);
            }
        }
        let method = reqwest::Method::from_bytes(method.as_bytes())
            .map_err(|e| CliError::new(format!("invalid HTTP method: {e}")))?;
        let mut request = self.http.request(method, url);
        if let Some(token) = &self.token {
            request = request.header(AUTHORIZATION, format!("Bearer {token}"));
        }
        if let Some(tz) = &self.timezone {
            request = request.header("X-Time-Zone", tz);
        }
        if let Some(accept) = accept {
            request = request.header(ACCEPT, accept);
        }
        for (key, value) in headers {
            request = request.header(*key, value);
        }
        if let Some(body) = body {
            let bytes = serde_json::to_vec(body)?;
            request = request.header(CONTENT_TYPE, "application/json").body(bytes);
        }
        let response = request.send().await?;
        let status = response.status();
        let headers = response.headers().clone();
        let body = response.bytes().await?.to_vec();
        if !status.is_success() {
            return Err(api_error(status, &body));
        }
        Ok(ApiResponse {
            status,
            headers,
            body,
        })
    }

    pub async fn request_json<T: DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        query: &[(&str, String)],
        body: Option<&Value>,
        headers: &[(&str, String)],
    ) -> Result<(T, HeaderMap), CliError> {
        let response = self
            .request(method, path, query, body, headers, None)
            .await?;
        let value = serde_json::from_slice::<T>(&response.body).map_err(|e| {
            CliError::new(format!(
                "invalid JSON response from server: {e}; body: {}",
                String::from_utf8_lossy(&response.body)
            ))
        })?;
        Ok((value, response.headers))
    }
}
