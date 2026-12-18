use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};
use taskpacifist_core::{Computed, FilterExpression, Task as DomainTask, TaskStatus, parse_filter};

pub use taskpacifist_core::TaskStatus as Status;

fn double_option<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Annotation {
    pub entry: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    pub uuid: String,
    pub id: i64,
    pub description: String,
    pub status: TaskStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduled: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wait: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
    pub entry: String,
    pub modified: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recur: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rtype: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mask: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub imask: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    pub tags: Vec<String>,
    pub annotations: Vec<Annotation>,
    pub depends: Vec<String>,
    pub udas: Map<String, Value>,
    pub urgency: f64,
    pub virtual_tags: Vec<String>,
    pub is_blocked: bool,
    pub is_blocking: bool,
    pub is_ready: bool,
    pub revision: i64,
}

impl Task {
    pub fn from_domain(task: &DomainTask, computed: &Computed) -> Self {
        Self {
            uuid: task.uuid.to_string(),
            id: task.id,
            description: task.description.clone(),
            status: task.status,
            project: task.project.clone(),
            priority: task.priority.clone(),
            due: task.due.clone(),
            scheduled: task.scheduled.clone(),
            wait: task.wait.clone(),
            until: task.until.clone(),
            entry: task.entry.clone(),
            modified: task.modified.clone(),
            start: task.start.clone(),
            end: task.end.clone(),
            recur: task.recur.clone(),
            rtype: task.rtype.clone(),
            mask: task.mask.clone(),
            imask: task.imask,
            parent: task.parent.map(|u| u.to_string()),
            tags: task.tags.clone(),
            annotations: task
                .annotations
                .iter()
                .map(|a| Annotation {
                    entry: a.entry.clone(),
                    description: a.description.clone(),
                })
                .collect(),
            depends: task.depends.iter().map(|u| u.to_string()).collect(),
            udas: task.udas.clone(),
            urgency: computed.urgency,
            virtual_tags: computed.virtual_tags.clone(),
            is_blocked: computed.is_blocked,
            is_blocking: computed.is_blocking,
            is_ready: computed.is_ready,
            revision: task.revision,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskCreate {
    pub description: String,
    pub project: Option<String>,
    pub priority: Option<String>,
    pub due: Option<String>,
    pub scheduled: Option<String>,
    pub wait: Option<String>,
    pub until: Option<String>,
    pub recur: Option<String>,
    pub rtype: Option<String>,
    pub tags: Option<Vec<String>>,
    pub annotations: Option<Vec<AnnotationInput>>,
    pub depends: Option<Vec<String>>,
    pub udas: Option<Map<String, Value>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnnotationInput {
    pub entry: Option<String>,
    pub description: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskSet {
    #[serde(default, deserialize_with = "double_option")]
    pub description: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub project: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub priority: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub due: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub scheduled: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub wait: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub until: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub recur: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub rtype: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub udas: Option<Option<Map<String, Value>>>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskModification {
    pub set: Option<TaskSet>,
    pub unset: Option<Vec<String>>,
    pub add_tags: Option<Vec<String>>,
    pub remove_tags: Option<Vec<String>>,
    pub add_depends: Option<Vec<String>>,
    pub remove_depends: Option<Vec<String>>,
    pub add_annotations: Option<Vec<AnnotationInput>>,
    pub remove_annotations: Option<Vec<Annotation>>,
    pub append_description: Option<String>,
    pub prepend_description: Option<String>,
}

impl TaskModification {
    pub fn is_empty(&self) -> bool {
        self.set
            .as_ref()
            .map(|s| {
                s.description.is_none()
                    && s.project.is_none()
                    && s.priority.is_none()
                    && s.due.is_none()
                    && s.scheduled.is_none()
                    && s.wait.is_none()
                    && s.until.is_none()
                    && s.recur.is_none()
                    && s.rtype.is_none()
                    && s.udas.is_none()
            })
            .unwrap_or(true)
            && self.unset.as_ref().map(|v| v.is_empty()).unwrap_or(true)
            && self.add_tags.as_ref().map(|v| v.is_empty()).unwrap_or(true)
            && self
                .remove_tags
                .as_ref()
                .map(|v| v.is_empty())
                .unwrap_or(true)
            && self
                .add_depends
                .as_ref()
                .map(|v| v.is_empty())
                .unwrap_or(true)
            && self
                .remove_depends
                .as_ref()
                .map(|v| v.is_empty())
                .unwrap_or(true)
            && self
                .add_annotations
                .as_ref()
                .map(|v| v.is_empty())
                .unwrap_or(true)
            && self
                .remove_annotations
                .as_ref()
                .map(|v| v.is_empty())
                .unwrap_or(true)
            && self.append_description.is_none()
            && self.prepend_description.is_none()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Filter {
    Raw(String),
    Expression(FilterExpression),
}

impl Filter {
    pub fn to_expression(&self) -> Result<FilterExpression, String> {
        match self {
            Filter::Raw(s) => parse_filter(s),
            Filter::Expression(e) => Ok(e.clone()),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct TaskQuery {
    pub filter: Option<Filter>,
    pub report: Option<String>,
    pub context: Option<String>,
    pub sort: Option<String>,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ExportQuery {
    pub filter: Option<Filter>,
    pub report: Option<String>,
    pub context: Option<String>,
    pub sort: Option<String>,
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportColumn {
    pub name: String,
    pub label: Option<String>,
    pub format: Option<String>,
    pub width: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReportInfo {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub columns: Vec<ReportColumn>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filter: Option<Filter>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskQueryResult {
    pub tasks: Vec<Task>,
    pub total: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report: Option<ReportInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CountResult {
    pub count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskMutationResult {
    pub task: Task,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub created: Vec<Task>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub revision: i64,
    pub values: std::collections::BTreeMap<String, String>,
    #[serde(rename = "updatedAt", skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ConfigPatch {
    pub set: Option<std::collections::BTreeMap<String, String>>,
    pub unset: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Info {
    pub server_version: String,
    pub api_version: String,
    pub taskwarrior_compatibility: String,
    pub user: UserInfo,
    pub time_zone: String,
    pub capabilities: Capabilities,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserInfo {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    pub query_methods: Vec<String>,
    pub filter_expressions: bool,
    pub recurrence: bool,
    pub undo: bool,
    pub import_export: bool,
    pub contexts: bool,
    pub sync: bool,
    pub analytics: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectSummary {
    pub name: String,
    #[serde(rename = "pendingCount")]
    pub pending_count: i64,
    #[serde(rename = "totalCount")]
    pub total_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectsResponse {
    pub projects: Vec<ProjectSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TagSummary {
    pub name: String,
    #[serde(rename = "pendingCount")]
    pub pending_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TagsResponse {
    pub tags: Vec<TagSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReportsResponse {
    pub reports: Vec<ReportInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskExport {
    pub id: i64,
    pub uuid: String,
    pub description: String,
    pub status: TaskStatus,
    #[serde(flatten)]
    pub fields: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FieldError {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pointer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parameter: Option<String>,
    pub code: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Problem {
    #[serde(rename = "type")]
    pub problem_type: String,
    pub title: String,
    pub status: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<FieldError>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextDefinition {
    #[serde(default)]
    pub description: Option<String>,
    pub filter: Filter,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Context {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub filter: Filter,
    pub active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextsResponse {
    pub contexts: Vec<Context>,
    pub active: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveContext {
    pub name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportResult {
    pub imported: i64,
    pub merged: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tasks: Vec<Task>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskActionRequest {
    pub filter: Filter,
    pub action: String,
    pub modification: Option<TaskModification>,
    pub annotation: Option<AnnotationInput>,
    pub annotation_pattern: Option<String>,
    #[serde(default = "default_true")]
    pub atomic: bool,
    pub context: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActionError {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identifier: Option<String>,
    pub code: String,
    pub detail: String,
}

impl ActionError {
    pub fn new(
        identifier: Option<String>,
        code: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            identifier,
            code: code.into(),
            detail: detail.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskActionResult {
    pub matched: i64,
    pub applied: i64,
    #[serde(default)]
    pub tasks: Vec<Task>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub created: Vec<Task>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<ActionError>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Operation {
    pub id: String,
    pub command: String,
    pub timestamp: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub affected_count: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoStack {
    pub operations: Vec<Operation>,
    pub can_undo: bool,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UndoRequest {
    pub operation_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UndoResult {
    pub reverted: Operation,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tasks: Vec<Task>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub created: Vec<Task>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatsResponse {
    pub total: i64,
    pub pending: i64,
    pub waiting: i64,
    pub completed: i64,
    pub deleted: i64,
    pub recurring: i64,
    pub overdue: i64,
    pub due_today: i64,
    pub completed_today: i64,
    pub completed_week: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oldest_pending: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub newest_pending: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SummaryBucket {
    pub name: String,
    pub count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SummaryResponse {
    pub total: i64,
    pub pending: i64,
    pub completed: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub projects: Vec<SummaryBucket>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub priorities: Vec<SummaryBucket>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<SummaryBucket>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryMonth {
    pub month: String,
    pub completed: i64,
    pub created: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryBucket {
    pub period: String,
    pub added: i64,
    pub completed: i64,
    pub deleted: i64,
    pub net: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryResponse {
    pub months: Vec<HistoryMonth>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub buckets: Vec<HistoryBucket>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub period: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimesheetEntry {
    pub id: i64,
    pub uuid: String,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub completed_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimesheetDay {
    pub date: String,
    pub entries: Vec<TimesheetEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimesheetResponse {
    pub days: Vec<TimesheetDay>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalendarDay {
    pub date: String,
    pub due: i64,
    pub pending: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalendarResponse {
    pub month: String,
    pub days: Vec<CalendarDay>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BurndownPoint {
    pub date: String,
    pub pending: i64,
    #[serde(default)]
    pub started: i64,
    pub completed: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BurndownResponse {
    pub points: Vec<BurndownPoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub period: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cumulative: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthResponse {
    pub status: String,
    pub version: String,
    pub uptime_seconds: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MetricsResponse {
    pub uptime_seconds: u64,
    pub requests_total: u64,
    pub client_errors_total: u64,
    pub server_errors_total: u64,
    pub rate_limited_total: u64,
    pub mutations_total: u64,
    pub in_flight: u64,
    pub latency_ms_avg: f64,
    pub latency_ms_max: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEntry {
    pub id: String,
    pub timestamp: String,
    pub request_id: String,
    pub method: String,
    pub path: String,
    pub status: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditLogResponse {
    pub total: u64,
    pub entries: Vec<AuditEntry>,
}
