use std::sync::Mutex;

use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::CliError;

const SESSION_HEADER: &str = "x-taskpacifist-hook-session";
const COMMAND_HEADER: &str = "x-taskpacifist-hook-command";
const ARGS_HEADER: &str = "x-taskpacifist-hook-args";
const RC_HEADER: &str = "x-taskpacifist-hook-rc";
const FEEDBACK_HEADER: &str = "x-taskpacifist-hook-feedback";

#[derive(Default)]
struct HookContext {
    session: Option<String>,
    command: Option<String>,
    args: Option<String>,
}

pub struct ApiClient {
    base: String,
    token: Option<String>,
    timezone: Option<String>,
    hook_rc: Option<String>,
    hook_context: Mutex<HookContext>,
    feedback: Mutex<Vec<String>>,
    http: reqwest::Client,
}

pub struct ApiResponse {
    pub status: reqwest::StatusCode,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        let b = *byte;
        let unreserved = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if unreserved {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = &input[i + 1..i + 3];
            if let Ok(value) = u8::from_str_radix(hex, 16) {
                out.push(value);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn api_error(status: reqwest::StatusCode, body: &[u8]) -> CliError {
    let value: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let detail = value
        .get("detail")
        .and_then(|v| v.as_str())
        .or_else(|| value.get("title").and_then(|v| v.as_str()))
        .unwrap_or("request failed");
    let code = value.get("code").and_then(|v| v.as_str());
    if code == Some("hook_error") {
        return CliError::hook(detail.to_string());
    }
    if code == Some("validation_failed") {
        let lines: Vec<String> = value
            .get("errors")
            .and_then(|v| v.as_array())
            .map(|errors| {
                errors
                    .iter()
                    .filter_map(|error| error.get("detail").and_then(|v| v.as_str()))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        if !lines.is_empty() {
            return CliError::usage(lines.join("\n"));
        }
        return CliError::usage(detail.to_string());
    }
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
        let base = if trimmed.ends_with("/api/v1") {
            trimmed.to_string()
        } else {
            let root = trimmed.strip_suffix("/v1").unwrap_or(trimmed);
            format!("{root}/api/v1")
        };
        let token = std::env::var("TASKPACIFIST_TOKEN")
            .ok()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        let timezone = iana_time_zone::get_timezone().ok();
        let hook_rc = std::env::var("TASKRC")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .or_else(|| {
                std::env::var("HOME")
                    .ok()
                    .map(|home| format!("{home}/.taskrc"))
            });
        let http = reqwest::Client::builder()
            .build()
            .map_err(|e| CliError::new(format!("failed to build HTTP client: {e}")))?;
        Ok(Self {
            base,
            token,
            timezone,
            hook_rc,
            hook_context: Mutex::new(HookContext::default()),
            feedback: Mutex::new(Vec::new()),
            http,
        })
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    pub fn set_hook_context(
        &self,
        session: Option<String>,
        command: Option<String>,
        args: Option<String>,
    ) {
        if let Ok(mut ctx) = self.hook_context.lock() {
            ctx.session = session;
            ctx.command = command;
            ctx.args = args;
        }
    }

    pub fn clear_hook_context(&self) {
        self.set_hook_context(None, None, None);
    }

    pub async fn start_hook_session(&self, rc: &[(&str, String)]) -> Result<(), CliError> {
        self.request("POST", "/hooks/launch", rc, None, &[], None)
            .await
            .map(|_| ())
    }

    pub async fn finish_hook_session(&self, rc: &[(&str, String)]) -> Result<(), CliError> {
        self.request("POST", "/hooks/exit", rc, None, &[], None)
            .await
            .map(|_| ())
    }

    pub fn take_feedback(&self) -> Vec<String> {
        self.feedback
            .lock()
            .map(|mut lines| std::mem::take(&mut *lines))
            .unwrap_or_default()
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
        let hook_headers: Vec<(&'static str, String)> = {
            let ctx = self
                .hook_context
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut pairs = Vec::new();
            if let Some(session) = &ctx.session {
                pairs.push((SESSION_HEADER, percent_encode(session)));
            }
            if let Some(command) = &ctx.command {
                pairs.push((COMMAND_HEADER, percent_encode(command)));
            }
            if let Some(args) = &ctx.args {
                pairs.push((ARGS_HEADER, percent_encode(args)));
            }
            if let Some(rc) = &self.hook_rc {
                pairs.push((RC_HEADER, percent_encode(rc)));
            }
            pairs
        };
        for (key, value) in hook_headers {
            request = request.header(key, value);
        }
        for (key, value) in headers {
            request = request.header(*key, value);
        }
        if let Some(body) = body {
            let bytes = serde_json::to_vec(body)?;
            request = request.header(CONTENT_TYPE, "application/json").body(bytes);
        }
        let response = match request.send().await {
            Ok(response) => response,
            Err(err) if err.is_connect() || err.is_timeout() => {
                return Err(CliError::new(format!(
                    "Unable to connect to the Taskpacifist server at {}. Make sure the server is running and that TASKPACIFIST_URL is set correctly.",
                    self.base
                )));
            }
            Err(err) => return Err(CliError::new(format!("HTTP request failed: {err}"))),
        };
        let status = response.status();
        let headers = response.headers().clone();
        let body = match response.bytes().await {
            Ok(bytes) => bytes.to_vec(),
            Err(err) if err.is_connect() || err.is_timeout() => {
                return Err(CliError::new(format!(
                    "Unable to connect to the Taskpacifist server at {}. Make sure the server is running and that TASKPACIFIST_URL is set correctly.",
                    self.base
                )));
            }
            Err(err) => return Err(CliError::new(format!("HTTP request failed: {err}"))),
        };
        if let Ok(mut feedback) = self.feedback.lock() {
            for value in headers.get_all(FEEDBACK_HEADER) {
                if let Ok(raw) = value.to_str() {
                    feedback.push(percent_decode(raw));
                }
            }
        }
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
