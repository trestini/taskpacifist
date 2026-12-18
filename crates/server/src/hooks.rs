use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::http::HeaderMap;
use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeZone, Utc};
use serde_json::{Map, Value};
use taskpacifist_core::{
    Annotation as DomainAnnotation, Task as DomainTask, TaskStatus, format_utc,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::error::ApiError;
use crate::state::AppState;

pub const SESSION_HEADER: &str = "x-taskpacifist-hook-session";
pub const COMMAND_HEADER: &str = "x-taskpacifist-hook-command";
pub const ARGS_HEADER: &str = "x-taskpacifist-hook-args";
pub const RC_HEADER: &str = "x-taskpacifist-hook-rc";
pub const FEEDBACK_HEADER: &str = "x-taskpacifist-hook-feedback";

#[derive(Debug, Clone)]
pub struct HookSession {
    pub launched: bool,
    pub aborted: bool,
    pub changes: BTreeMap<String, DomainTask>,
    pub created: Instant,
}

impl HookSession {
    pub fn new() -> Self {
        Self {
            launched: true,
            aborted: false,
            changes: BTreeMap::new(),
            created: Instant::now(),
        }
    }
}

impl Default for HookSession {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone)]
pub struct HookFailure {
    pub errors: Vec<String>,
}

impl HookFailure {
    fn single(message: impl Into<String>) -> Self {
        Self {
            errors: vec![message.into()],
        }
    }

    pub fn detail(&self) -> String {
        self.errors.join("\n")
    }
}

impl From<HookFailure> for ApiError {
    fn from(value: HookFailure) -> Self {
        ApiError::hook_error(value.detail())
    }
}

#[derive(Debug, Clone)]
struct HookInvocation {
    command: String,
    args: String,
    rc: String,
    data: String,
    version: String,
}

impl HookInvocation {
    fn args_vec(&self) -> Vec<String> {
        vec![
            "api:2".to_string(),
            format!("args:{}", self.args),
            format!("command:{}", self.command),
            format!("rc:{}", self.rc),
            format!("data:{}", self.data),
            format!("version:{}", self.version),
        ]
    }
}

#[derive(Clone)]
pub struct Hooks {
    enabled: bool,
    scripts: Vec<PathBuf>,
    session: Option<String>,
    sessions: Arc<Mutex<HashMap<String, HookSession>>>,
    invocation: HookInvocation,
    timeout_ms: u64,
}

struct RawHookOutput {
    success: bool,
    json_lines: Vec<String>,
    feedback_lines: Vec<String>,
    stderr_lines: Vec<String>,
}

fn parse_bool(value: &str) -> bool {
    !matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "0" | "false" | "no" | "off" | "n" | "f"
    )
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn expand_home(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed == "~" {
        return home_dir();
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        return home_dir().join(rest);
    }
    PathBuf::from(trimmed)
}

fn data_location(values: &BTreeMap<String, String>) -> PathBuf {
    values
        .get("data.location")
        .map(|v| v.trim())
        .filter(|v| !v.is_empty())
        .map(expand_home)
        .unwrap_or_else(|| home_dir().join(".task"))
}

fn hooks_location(values: &BTreeMap<String, String>) -> PathBuf {
    if let Some(loc) = values
        .get("hooks.location")
        .map(|v| v.trim())
        .filter(|v| !v.is_empty())
    {
        return expand_home(loc);
    }
    data_location(values).join("hooks")
}

fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn discover_scripts(values: &BTreeMap<String, String>) -> Vec<PathBuf> {
    let dir = hooks_location(values);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut scripts: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| is_executable(path))
        .collect();
    scripts.sort_by(|a, b| a.to_string_lossy().cmp(&b.to_string_lossy()));
    scripts
}

fn decode_header(headers: &HeaderMap, name: &str) -> Option<String> {
    let raw = headers.get(name)?.to_str().ok()?.trim();
    if raw.is_empty() {
        return None;
    }
    Some(percent_decode(raw))
}

fn scripts_for_event(scripts: &[PathBuf], event: &str) -> Vec<PathBuf> {
    let needle = format!("/{event}");
    scripts
        .iter()
        .filter(|path| path.to_string_lossy().contains(&needle))
        .cloned()
        .collect()
}

impl Hooks {
    pub fn from_request(
        state: &AppState,
        headers: &HeaderMap,
        values: &BTreeMap<String, String>,
        default_command: &str,
    ) -> Self {
        let enabled = values.get("hooks").map(|v| parse_bool(v)).unwrap_or(true);
        let scripts = if enabled {
            discover_scripts(values)
        } else {
            Vec::new()
        };
        let session = decode_header(headers, SESSION_HEADER);
        let command =
            decode_header(headers, COMMAND_HEADER).unwrap_or_else(|| default_command.to_string());
        let args = decode_header(headers, ARGS_HEADER).unwrap_or_else(|| format!("task {command}"));
        let rc = decode_header(headers, RC_HEADER)
            .unwrap_or_else(|| home_dir().join(".taskrc").to_string_lossy().to_string());
        let data = data_location(values).to_string_lossy().to_string();
        Self {
            enabled,
            scripts,
            session,
            sessions: state.hook_sessions.clone(),
            invocation: HookInvocation {
                command,
                args,
                rc,
                data,
                version: state.server_version.clone(),
            },
            timeout_ms: state.hardening.hook_timeout_ms,
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    async fn record_change(&self, task: &DomainTask) {
        if !self.enabled {
            return;
        }
        let Some(session_id) = &self.session else {
            return;
        };
        let mut sessions = self.sessions.lock().await;
        if let Some(session) = sessions.get_mut(session_id)
            && !session.aborted
        {
            session.changes.insert(task.uuid.to_string(), task.clone());
        }
    }

    async fn mark_aborted(&self) {
        let Some(session_id) = &self.session else {
            return;
        };
        let mut sessions = self.sessions.lock().await;
        if let Some(session) = sessions.get_mut(session_id) {
            session.aborted = true;
        }
    }

    async fn run_script(
        &self,
        script: &Path,
        stdin_text: &str,
    ) -> Result<RawHookOutput, HookFailure> {
        let script_name = script.to_string_lossy().to_string();
        let mut command = tokio::process::Command::new(script);
        command
            .args(self.invocation.args_vec())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(err) => {
                return Err(HookFailure {
                    errors: vec![
                        format!("Failed to execute '{script_name}' Error: {err}"),
                        format!(
                            "Hook Error: Expected feedback from failing hook script: {script_name}"
                        ),
                    ],
                });
            }
        };
        let mut stdin = child.stdin.take();
        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let input = stdin_text.as_bytes().to_vec();
        let io_future = async {
            if let Some(mut stdin) = stdin.take() {
                let _ = stdin.write_all(&input).await;
                let _ = stdin.shutdown().await;
                drop(stdin);
            }
            let read_output = async {
                let mut buffer = Vec::new();
                if let Some(mut reader) = stdout_pipe {
                    let _ = reader.read_to_end(&mut buffer).await;
                }
                buffer
            };
            let read_error = async {
                let mut buffer = Vec::new();
                if let Some(mut reader) = stderr_pipe {
                    let _ = reader.read_to_end(&mut buffer).await;
                }
                buffer
            };
            let (out, err) = tokio::join!(read_output, read_error);
            let status = child.wait().await;
            (status, out, err)
        };
        let joined = if self.timeout_ms == 0 {
            Ok(io_future.await)
        } else {
            tokio::time::timeout(Duration::from_millis(self.timeout_ms), io_future).await
        };
        let (status, stdout_bytes, stderr_bytes) = match joined {
            Ok((status, out, err)) => {
                let status = match status {
                    Ok(status) => status,
                    Err(err) => {
                        return Err(HookFailure::single(format!(
                            "Failed to execute '{script_name}' Error: {err}"
                        )));
                    }
                };
                (status, out, err)
            }
            Err(_) => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                return Err(HookFailure::single(format!(
                    "Hook Error: Hook script timed out after {} ms: {script_name}",
                    self.timeout_ms
                )));
            }
        };
        let stdout = String::from_utf8_lossy(&stdout_bytes);
        let stderr = String::from_utf8_lossy(&stderr_bytes);
        let mut json_lines = Vec::new();
        let mut feedback_lines = Vec::new();
        for line in stdout.lines() {
            let line = line.trim_end_matches('\r');
            if line.len() > 2 && line.starts_with('{') && line.ends_with('}') {
                json_lines.push(line.to_string());
            } else if !line.trim().is_empty() {
                feedback_lines.push(line.to_string());
            }
        }
        let stderr_lines: Vec<String> = stderr
            .lines()
            .map(|line| line.trim_end_matches('\r').to_string())
            .filter(|line| !line.trim().is_empty())
            .collect();
        Ok(RawHookOutput {
            success: status.success(),
            json_lines,
            feedback_lines,
            stderr_lines,
        })
    }

    fn script_name(script: &Path) -> String {
        script
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| script.to_string_lossy().to_string())
    }

    async fn run_feedback_event(&self, event: &str, stdin_text: &str) -> Result<(), HookFailure> {
        let scripts = scripts_for_event(&self.scripts, event);
        for script in scripts {
            let name = Self::script_name(&script);
            let output = self.run_script(&script, stdin_text).await?;
            for line in &output.stderr_lines {
                push_feedback(line.clone());
            }
            if !output.json_lines.is_empty() {
                return Err(HookFailure::single(format!(
                    "Hook Error: Expected 0 JSON task(s), found {}, in hook script: {name}",
                    output.json_lines.len()
                )));
            }
            if !output.success {
                let errors = if output.feedback_lines.is_empty() {
                    vec![format!(
                        "Hook Error: Expected feedback from failing hook script: {name}"
                    )]
                } else {
                    output.feedback_lines.clone()
                };
                return Err(HookFailure { errors });
            }
            for line in &output.feedback_lines {
                push_feedback(line.clone());
            }
        }
        Ok(())
    }

    async fn run_task_event(
        &self,
        event: &str,
        mut lines: Vec<String>,
        propagate_idx: usize,
        expected_uuid: Uuid,
    ) -> Result<Vec<String>, HookFailure> {
        let scripts = scripts_for_event(&self.scripts, event);
        for script in scripts {
            let name = Self::script_name(&script);
            let stdin_text = if lines.is_empty() {
                String::new()
            } else {
                format!("{}\n", lines.join("\n"))
            };
            let output = self.run_script(&script, &stdin_text).await?;
            for line in &output.stderr_lines {
                push_feedback(line.clone());
            }
            if !output.success {
                let errors = if output.feedback_lines.is_empty() {
                    vec![format!(
                        "Hook Error: Expected feedback from failing hook script: {name}"
                    )]
                } else {
                    output.feedback_lines.clone()
                };
                return Err(HookFailure { errors });
            }
            if output.json_lines.len() != 1 {
                return Err(HookFailure::single(format!(
                    "Hook Error: Expected 1 JSON task(s), found {}, in hook script: {name}",
                    output.json_lines.len()
                )));
            }
            let line = &output.json_lines[0];
            validate_task_json_line(line, &name, expected_uuid)?;
            for line in &output.feedback_lines {
                push_feedback(line.clone());
            }
            lines[propagate_idx] = output.json_lines[0].clone();
        }
        Ok(lines)
    }

    pub async fn on_launch(&self) -> Result<(), HookFailure> {
        if !self.enabled {
            return Ok(());
        }
        if let Err(err) = self.run_feedback_event("on-launch", "").await {
            self.mark_aborted().await;
            return Err(err);
        }
        Ok(())
    }

    pub async fn on_exit(&self, changed: &[DomainTask]) -> Result<(), HookFailure> {
        if !self.enabled {
            return Ok(());
        }
        let stdin_text = if changed.is_empty() {
            String::new()
        } else {
            let lines: Vec<String> = changed
                .iter()
                .map(|task| task_to_hook_json(task).to_string())
                .collect();
            format!("{}\n", lines.join("\n"))
        };
        if let Err(err) = self.run_feedback_event("on-exit", &stdin_text).await {
            self.mark_aborted().await;
            return Err(err);
        }
        Ok(())
    }

    pub async fn on_add(&self, task: &mut DomainTask) -> Result<(), HookFailure> {
        if !self.enabled {
            return Ok(());
        }
        self.record_change(task).await;
        if scripts_for_event(&self.scripts, "on-add").is_empty() {
            return Ok(());
        }
        let original = task.clone();
        let lines = vec![task_to_hook_json(&original).to_string()];
        let lines = match self.run_task_event("on-add", lines, 0, original.uuid).await {
            Ok(lines) => lines,
            Err(err) => {
                self.mark_aborted().await;
                return Err(err);
            }
        };
        match parse_hook_task(&original, &lines[0]) {
            Ok(parsed) => {
                *task = parsed;
                Ok(())
            }
            Err(err) => {
                self.mark_aborted().await;
                Err(err)
            }
        }
    }

    pub async fn on_modify(
        &self,
        before: &DomainTask,
        after: &mut DomainTask,
    ) -> Result<(), HookFailure> {
        if !self.enabled {
            return Ok(());
        }
        self.record_change(after).await;
        if scripts_for_event(&self.scripts, "on-modify").is_empty() {
            return Ok(());
        }
        let original = before.clone();
        let base = after.clone();
        let lines = vec![
            task_to_hook_json(&original).to_string(),
            task_to_hook_json(&base).to_string(),
        ];
        let lines = match self
            .run_task_event("on-modify", lines, 1, original.uuid)
            .await
        {
            Ok(lines) => lines,
            Err(err) => {
                self.mark_aborted().await;
                return Err(err);
            }
        };
        match parse_hook_task(&base, &lines[1]) {
            Ok(parsed) => {
                *after = parsed;
                Ok(())
            }
            Err(err) => {
                self.mark_aborted().await;
                Err(err)
            }
        }
    }
}

fn validate_task_json_line(
    line: &str,
    script_name: &str,
    expected_uuid: Uuid,
) -> Result<(), HookFailure> {
    let value: Value = serde_json::from_str(line)
        .map_err(|_| HookFailure::single(format!("Hook Error: JSON syntax error in: {line}")))?;
    let Some(obj) = value.as_object() else {
        return Err(HookFailure::single(format!(
            "Hook Error: JSON Object '{{...}}' expected from hook script: {script_name}\nHook Error: JSON failed to parse: {line}"
        )));
    };
    if !obj.contains_key("description") {
        return Err(HookFailure::single(format!(
            "Hook Error: JSON Object missing 'description' attribute from hook script: {script_name}\nHook Error: JSON failed to parse: {line}"
        )));
    }
    let Some(uuid_value) = obj.get("uuid") else {
        return Err(HookFailure::single(format!(
            "Hook Error: JSON Object missing 'uuid' attribute from hook script: {script_name}\nHook Error: JSON failed to parse: {line}"
        )));
    };
    let Value::String(raw_uuid) = uuid_value else {
        return Err(HookFailure::single(format!(
            "Hook Error: JSON must be for the same task: {expected_uuid}, in hook script: {script_name}"
        )));
    };
    let parsed = Uuid::parse_str(raw_uuid).ok();
    if parsed != Some(expected_uuid) {
        return Err(HookFailure::single(format!(
            "Hook Error: JSON must be for the same task: {expected_uuid} != {raw_uuid}, in hook script: {script_name}"
        )));
    }
    Ok(())
}

fn compact_date(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return taskpacifist_core::format_compact(dt.with_timezone(&Utc));
    }
    if let Ok(ndt) = NaiveDateTime::parse_from_str(trimmed, "%Y%m%dT%H%M%SZ") {
        return taskpacifist_core::format_compact(Utc.from_utc_datetime(&ndt));
    }
    trimmed.to_string()
}

fn task_to_hook_json(task: &DomainTask) -> Value {
    let mut obj = Map::new();
    obj.insert(
        "description".to_string(),
        Value::String(task.description.clone()),
    );
    let status = match task.status {
        TaskStatus::Waiting => "pending",
        other => other.as_str(),
    };
    obj.insert("status".to_string(), Value::String(status.to_string()));
    obj.insert("uuid".to_string(), Value::String(task.uuid.to_string()));
    if let Some(v) = &task.project {
        obj.insert("project".to_string(), Value::String(v.clone()));
    }
    if let Some(v) = &task.priority {
        obj.insert("priority".to_string(), Value::String(v.clone()));
    }
    for (key, value) in [
        ("due", &task.due),
        ("scheduled", &task.scheduled),
        ("wait", &task.wait),
        ("until", &task.until),
        ("start", &task.start),
        ("end", &task.end),
    ] {
        if let Some(v) = value {
            obj.insert(key.to_string(), Value::String(compact_date(v)));
        }
    }
    obj.insert(
        "entry".to_string(),
        Value::String(compact_date(&task.entry)),
    );
    obj.insert(
        "modified".to_string(),
        Value::String(compact_date(&task.modified)),
    );
    if let Some(v) = &task.recur {
        obj.insert("recur".to_string(), Value::String(v.clone()));
    }
    if let Some(v) = &task.rtype {
        obj.insert("rtype".to_string(), Value::String(v.clone()));
    }
    if let Some(v) = &task.mask {
        obj.insert("mask".to_string(), Value::String(v.clone()));
    }
    if let Some(v) = task.imask {
        obj.insert("imask".to_string(), Value::Number(v.into()));
    }
    if let Some(v) = task.parent {
        obj.insert("parent".to_string(), Value::String(v.to_string()));
    }
    if !task.tags.is_empty() {
        let mut tags = task.tags.clone();
        tags.sort();
        obj.insert(
            "tags".to_string(),
            Value::Array(tags.into_iter().map(Value::String).collect()),
        );
    }
    if !task.annotations.is_empty() {
        let annotations = task
            .annotations
            .iter()
            .map(|ann| {
                let mut item = Map::new();
                item.insert("entry".to_string(), Value::String(compact_date(&ann.entry)));
                item.insert(
                    "description".to_string(),
                    Value::String(ann.description.clone()),
                );
                Value::Object(item)
            })
            .collect();
        obj.insert("annotations".to_string(), Value::Array(annotations));
    }
    if !task.depends.is_empty() {
        let mut depends: Vec<String> = task.depends.iter().map(|u| u.to_string()).collect();
        depends.sort();
        obj.insert(
            "depends".to_string(),
            Value::Array(depends.into_iter().map(Value::String).collect()),
        );
    }
    for (key, value) in &task.udas {
        if !value.is_null() {
            obj.insert(key.clone(), value.clone());
        }
    }
    Value::Object(obj)
}

const KNOWN_HOOK_KEYS: &[&str] = &[
    "uuid",
    "id",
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
    "udas",
    "urgency",
    "revision",
];

fn hook_date_value(value: &Value, field: &str) -> Result<Option<String>, HookFailure> {
    match value {
        Value::Null => Ok(None),
        Value::String(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            parse_hook_date(trimmed)
                .map(Some)
                .map_err(|e| HookFailure::single(format!("Hook Error: invalid {field}: {e}")))
        }
        _ => Err(HookFailure::single(format!(
            "Hook Error: invalid {field}: expected a date string"
        ))),
    }
}

fn parse_hook_date(raw: &str) -> Result<String, String> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        return Ok(format_utc(dt.with_timezone(&Utc)));
    }
    if let Ok(ndt) = NaiveDateTime::parse_from_str(raw, "%Y%m%dT%H%M%SZ") {
        return Ok(format_utc(Utc.from_utc_datetime(&ndt)));
    }
    if let Ok(nd) = NaiveDate::parse_from_str(raw, "%Y%m%d") {
        let ndt = nd.and_hms_opt(0, 0, 0).expect("valid midnight");
        return Ok(format_utc(Utc.from_utc_datetime(&ndt)));
    }
    let ctx = taskpacifist_core::TimeContext::new(Utc::now(), chrono_tz::UTC);
    taskpacifist_core::parse_datetime(raw, &ctx).map(format_utc)
}

fn opt_string(obj: &Map<String, Value>, key: &str) -> Result<Option<String>, HookFailure> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed.to_string()))
            }
        }
        Some(_) => Err(HookFailure::single(format!(
            "Hook Error: attribute '{key}' must be a string"
        ))),
    }
}

fn parse_imask(value: &Value) -> Result<Option<i64>, HookFailure> {
    match value {
        Value::Null => Ok(None),
        Value::Number(n) => Ok(n.as_i64().or_else(|| n.as_f64().map(|f| f as i64))),
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                trimmed
                    .parse::<i64>()
                    .map(Some)
                    .map_err(|_| HookFailure::single(format!("Hook Error: invalid imask '{s}'")))
            }
        }
        _ => Err(HookFailure::single("Hook Error: invalid imask")),
    }
}

fn parse_hook_task(base: &DomainTask, line: &str) -> Result<DomainTask, HookFailure> {
    let value: Value = serde_json::from_str(line)
        .map_err(|e| HookFailure::single(format!("Hook Error: invalid JSON: {e}")))?;
    let obj = value
        .as_object()
        .ok_or_else(|| HookFailure::single("Hook Error: expected a JSON object"))?;
    let uuid = obj
        .get("uuid")
        .and_then(Value::as_str)
        .and_then(|s| Uuid::parse_str(s).ok())
        .ok_or_else(|| HookFailure::single("Hook Error: invalid uuid"))?;
    if uuid != base.uuid {
        return Err(HookFailure::single(format!(
            "Hook Error: JSON must be for the same task: {} != {}",
            base.uuid, uuid
        )));
    }
    let description = match obj.get("description") {
        Some(Value::String(s)) => s.clone(),
        _ => {
            return Err(HookFailure::single(
                "Hook Error: JSON Object missing 'description' attribute",
            ));
        }
    };
    let mut task = base.clone();
    task.uuid = base.uuid;
    task.id = base.id;
    task.revision = base.revision;
    task.description = description;
    task.status = match obj.get("status") {
        None | Some(Value::Null) => TaskStatus::Pending,
        Some(Value::String(s)) => TaskStatus::parse(s.trim())
            .ok_or_else(|| HookFailure::single(format!("Hook Error: invalid status '{s}'")))?,
        Some(_) => {
            return Err(HookFailure::single(
                "Hook Error: attribute 'status' must be a string",
            ));
        }
    };
    task.project = opt_string(obj, "project")?;
    task.priority = opt_string(obj, "priority")?;
    task.due = match obj.get("due") {
        Some(v) => hook_date_value(v, "due")?,
        None => None,
    };
    task.scheduled = match obj.get("scheduled") {
        Some(v) => hook_date_value(v, "scheduled")?,
        None => None,
    };
    task.wait = match obj.get("wait") {
        Some(v) => hook_date_value(v, "wait")?,
        None => None,
    };
    task.until = match obj.get("until") {
        Some(v) => hook_date_value(v, "until")?,
        None => None,
    };
    task.start = match obj.get("start") {
        Some(v) => hook_date_value(v, "start")?,
        None => None,
    };
    task.end = match obj.get("end") {
        Some(v) => hook_date_value(v, "end")?,
        None => None,
    };
    if let Some(v) = obj.get("entry") {
        if let Some(parsed) = hook_date_value(v, "entry")? {
            task.entry = parsed;
        }
    }
    if let Some(v) = obj.get("modified") {
        if let Some(parsed) = hook_date_value(v, "modified")? {
            task.modified = parsed;
        }
    }
    task.recur = opt_string(obj, "recur")?;
    task.rtype = opt_string(obj, "rtype")?;
    task.mask = opt_string(obj, "mask")?;
    task.imask = match obj.get("imask") {
        Some(v) => parse_imask(v)?,
        None => None,
    };
    task.parent = match opt_string(obj, "parent")? {
        None => None,
        Some(raw) => Some(Uuid::parse_str(&raw).map_err(|_| {
            HookFailure::single(format!("Hook Error: invalid parent uuid '{raw}'"))
        })?),
    };
    task.tags = match obj.get("tags") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => {
            let mut tags = Vec::new();
            for item in items {
                let tag = item.as_str().ok_or_else(|| {
                    HookFailure::single("Hook Error: tags must be an array of strings")
                })?;
                let trimmed = tag.trim();
                if !trimmed.is_empty() && !tags.iter().any(|existing: &String| existing == trimmed)
                {
                    tags.push(trimmed.to_string());
                }
            }
            tags
        }
        Some(_) => {
            return Err(HookFailure::single(
                "Hook Error: tags must be an array of strings",
            ));
        }
    };
    task.annotations = match obj.get("annotations") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => {
            let mut annotations = Vec::new();
            for item in items {
                let ann = item.as_object().ok_or_else(|| {
                    HookFailure::single("Hook Error: annotations must be objects")
                })?;
                let description = ann
                    .get("description")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        HookFailure::single("Hook Error: annotation description is required")
                    })?
                    .to_string();
                let entry = match ann.get("entry") {
                    Some(v) => hook_date_value(v, "annotation entry")?
                        .unwrap_or_else(|| base.modified.clone()),
                    None => base.modified.clone(),
                };
                annotations.push(DomainAnnotation { entry, description });
            }
            annotations
        }
        Some(_) => {
            return Err(HookFailure::single(
                "Hook Error: annotations must be an array",
            ));
        }
    };
    task.depends = match obj.get("depends") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => {
            let mut depends = Vec::new();
            for item in items {
                let raw = item.as_str().ok_or_else(|| {
                    HookFailure::single("Hook Error: depends must be an array of UUIDs")
                })?;
                let uuid = Uuid::parse_str(raw.trim()).map_err(|_| {
                    HookFailure::single(format!("Hook Error: invalid depends uuid '{raw}'"))
                })?;
                if !depends.contains(&uuid) {
                    depends.push(uuid);
                }
            }
            depends
        }
        Some(_) => {
            return Err(HookFailure::single(
                "Hook Error: depends must be an array of UUIDs",
            ));
        }
    };
    task.udas = Map::new();
    if let Some(Value::Object(map)) = obj.get("udas") {
        for (key, val) in map {
            if !val.is_null() {
                task.udas.insert(key.clone(), val.clone());
            }
        }
    }
    for (key, val) in obj {
        if KNOWN_HOOK_KEYS.contains(&key.as_str()) || val.is_null() {
            continue;
        }
        task.udas.insert(key.clone(), val.clone());
    }
    if task.status == TaskStatus::Pending
        && let Some(wait) = &task.wait
        && let Ok(dt) = DateTime::parse_from_rfc3339(wait)
        && dt.with_timezone(&Utc) > Utc::now()
    {
        task.status = TaskStatus::Waiting;
    }
    Ok(task)
}

pub fn percent_encode(input: &str) -> String {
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

pub fn percent_decode(input: &str) -> String {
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

pub fn prune_hook_sessions(
    sessions: &mut HashMap<String, HookSession>,
    ttl_secs: u64,
    max_sessions: usize,
) {
    let now = Instant::now();
    if ttl_secs > 0 {
        sessions.retain(|_, session| now.duration_since(session.created).as_secs() < ttl_secs);
    }
    if max_sessions > 0 {
        while sessions.len() >= max_sessions {
            let Some(oldest_key) = sessions
                .iter()
                .min_by_key(|(_, session)| session.created)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            sessions.remove(&oldest_key);
        }
    }
}

tokio::task_local! {
    static HOOK_FEEDBACK: RefCell<Vec<String>>;
}

pub fn push_feedback(line: String) {
    let _ = HOOK_FEEDBACK.try_with(|cell| {
        cell.borrow_mut().push(line);
    });
}

pub async fn collect_feedback<F: std::future::Future>(future: F) -> (F::Output, Vec<String>) {
    HOOK_FEEDBACK
        .scope(RefCell::new(Vec::new()), async move {
            let output = future.await;
            let feedback = HOOK_FEEDBACK
                .try_with(|cell| cell.borrow().clone())
                .unwrap_or_default();
            (output, feedback)
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session_age(age: Duration) -> HookSession {
        let mut session = HookSession::new();
        session.created = Instant::now() - age;
        session
    }

    #[test]
    fn prune_hook_sessions_removes_expired_and_oldest_sessions() {
        let mut sessions = HashMap::new();
        sessions.insert("fresh".to_string(), HookSession::new());
        sessions.insert("expired".to_string(), session_age(Duration::from_secs(600)));
        prune_hook_sessions(&mut sessions, 300, 0);
        assert!(sessions.contains_key("fresh"));
        assert!(!sessions.contains_key("expired"));

        let mut sessions = HashMap::new();
        sessions.insert("oldest".to_string(), session_age(Duration::from_secs(10)));
        sessions.insert("middle".to_string(), session_age(Duration::from_secs(5)));
        sessions.insert("newest".to_string(), HookSession::new());
        prune_hook_sessions(&mut sessions, 300, 3);
        assert_eq!(sessions.len(), 2);
        assert!(!sessions.contains_key("oldest"));
        assert!(sessions.contains_key("middle"));
        assert!(sessions.contains_key("newest"));
    }
}
