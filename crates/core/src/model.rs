use std::collections::{BTreeSet, HashMap, HashSet};

use chrono::{DateTime, Datelike, Duration, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::date::{TimeContext, format_utc};
use crate::urgency::{UrgencyConfig, calculate_urgency};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskStatus {
    Pending,
    Completed,
    Deleted,
    Waiting,
    Recurring,
}

impl TaskStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            TaskStatus::Pending => "pending",
            TaskStatus::Completed => "completed",
            TaskStatus::Deleted => "deleted",
            TaskStatus::Waiting => "waiting",
            TaskStatus::Recurring => "recurring",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "pending" => Some(TaskStatus::Pending),
            "completed" => Some(TaskStatus::Completed),
            "deleted" => Some(TaskStatus::Deleted),
            "waiting" => Some(TaskStatus::Waiting),
            "recurring" => Some(TaskStatus::Recurring),
            _ => None,
        }
    }

    pub fn is_open(self) -> bool {
        matches!(self, TaskStatus::Pending | TaskStatus::Waiting)
    }
}

impl std::fmt::Display for TaskStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Annotation {
    pub entry: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Task {
    pub uuid: Uuid,
    pub id: i64,
    pub description: String,
    pub status: TaskStatus,
    pub project: Option<String>,
    pub priority: Option<String>,
    pub due: Option<String>,
    pub scheduled: Option<String>,
    pub wait: Option<String>,
    pub until: Option<String>,
    pub entry: String,
    pub modified: String,
    pub start: Option<String>,
    pub end: Option<String>,
    pub recur: Option<String>,
    pub rtype: Option<String>,
    pub mask: Option<String>,
    pub imask: Option<i64>,
    pub parent: Option<Uuid>,
    pub tags: Vec<String>,
    pub annotations: Vec<Annotation>,
    pub depends: Vec<Uuid>,
    pub udas: serde_json::Map<String, serde_json::Value>,
    pub revision: i64,
}

impl Task {
    pub fn has_tag(&self, tag: &str) -> bool {
        self.tags.iter().any(|t| t == tag)
    }

    pub fn is_open(&self) -> bool {
        self.status.is_open()
    }

    pub fn get_uda_string(&self, name: &str) -> Option<String> {
        self.udas.get(name).and_then(|v| match v {
            serde_json::Value::String(s) => Some(s.clone()),
            serde_json::Value::Number(n) => Some(n.to_string()),
            serde_json::Value::Bool(b) => Some(b.to_string()),
            _ => None,
        })
    }

    pub fn get_attribute(&self, name: &str) -> Option<String> {
        match name.to_ascii_lowercase().as_str() {
            "uuid" => Some(self.uuid.to_string()),
            "id" => Some(self.id.to_string()),
            "description" => Some(self.description.clone()),
            "status" => Some(self.status.as_str().to_string()),
            "project" => self.project.clone(),
            "priority" => self.priority.clone(),
            "due" => self.due.clone(),
            "scheduled" => self.scheduled.clone(),
            "wait" => self.wait.clone(),
            "until" => self.until.clone(),
            "entry" => Some(self.entry.clone()),
            "modified" => Some(self.modified.clone()),
            "start" => self.start.clone(),
            "end" => self.end.clone(),
            "recur" => self.recur.clone(),
            "rtype" => self.rtype.clone(),
            "mask" => self.mask.clone(),
            "imask" => self.imask.map(|i| i.to_string()),
            "parent" => self.parent.map(|u| u.to_string()),
            "tags" => Some(self.tags.join(",")),
            "depends" => Some(
                self.depends
                    .iter()
                    .map(|u| u.to_string())
                    .collect::<Vec<_>>()
                    .join(","),
            ),
            _ => self.get_uda_string(name),
        }
    }

    pub fn is_date_attribute(name: &str) -> bool {
        matches!(
            name.to_ascii_lowercase().as_str(),
            "due" | "scheduled" | "wait" | "until" | "entry" | "modified" | "start" | "end"
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Computed {
    pub urgency: f64,
    pub virtual_tags: Vec<String>,
    pub is_blocked: bool,
    pub is_blocking: bool,
    pub is_ready: bool,
}

fn parse_stored(value: &Option<String>) -> Option<DateTime<Utc>> {
    value
        .as_deref()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.with_timezone(&Utc))
}

fn local_date_of(dt: DateTime<Utc>, ctx: &TimeContext) -> NaiveDate {
    dt.with_timezone(&ctx.tz).date_naive()
}

fn start_of_week(date: NaiveDate) -> NaiveDate {
    let offset = date.weekday().num_days_from_monday() as i64;
    date - Duration::days(offset)
}

/// Materializes waiting tasks whose `wait` timestamp has passed by switching
/// their in-memory status to pending.
pub fn refresh_waiting(tasks: &mut [Task], now: DateTime<Utc>) {
    for task in tasks {
        if task.status != TaskStatus::Waiting {
            continue;
        }
        let expired = task
            .wait
            .as_deref()
            .and_then(|raw| chrono::DateTime::parse_from_rfc3339(raw).ok())
            .map(|dt| dt.with_timezone(&Utc) <= now)
            .unwrap_or(true);
        if expired {
            task.status = TaskStatus::Pending;
        }
    }
}

pub fn compute_all(tasks: &[Task], ctx: &TimeContext) -> HashMap<Uuid, Computed> {
    compute_all_with_config(tasks, ctx, &UrgencyConfig::default())
}

pub fn compute_all_with_config(
    tasks: &[Task],
    ctx: &TimeContext,
    urgency_config: &UrgencyConfig,
) -> HashMap<Uuid, Computed> {
    let by_uuid: HashMap<Uuid, &Task> = tasks.iter().map(|t| (t.uuid, t)).collect();
    let mut blocked_by_other: HashMap<Uuid, bool> = HashMap::new();
    let mut blocking: HashSet<Uuid> = HashSet::new();
    let mut blocked_tasks: HashMap<Uuid, Vec<Uuid>> = HashMap::new();

    for task in tasks {
        if !task.is_open() {
            continue;
        }
        for dep in &task.depends {
            if let Some(dep_task) = by_uuid.get(dep) {
                if dep_task.is_open() {
                    blocked_by_other.insert(task.uuid, true);
                    blocking.insert(*dep);
                    blocked_tasks.entry(*dep).or_default().push(task.uuid);
                }
            }
        }
    }

    let now = ctx.now;
    let local_now = ctx.local_now();
    let today = local_now.date_naive();
    let week_start = start_of_week(today);
    let week_end = week_start + Duration::days(6);
    let month_start = NaiveDate::from_ymd_opt(today.year(), today.month(), 1).unwrap_or(today);
    let next_month = if today.month() == 12 {
        NaiveDate::from_ymd_opt(today.year() + 1, 1, 1)
    } else {
        NaiveDate::from_ymd_opt(today.year(), today.month() + 1, 1)
    };
    let month_end = next_month.map(|d| d - Duration::days(1)).unwrap_or(today);
    let quarter = (today.month() - 1) / 3;
    let qs_month = quarter * 3 + 1;
    let quarter_start = NaiveDate::from_ymd_opt(today.year(), qs_month, 1).unwrap_or(today);
    let quarter_end = if qs_month + 3 > 12 {
        NaiveDate::from_ymd_opt(today.year(), 12, 31)
    } else {
        NaiveDate::from_ymd_opt(today.year(), qs_month + 3, 1).map(|d| d - Duration::days(1))
    }
    .unwrap_or(today);
    let year_start = NaiveDate::from_ymd_opt(today.year(), 1, 1).unwrap_or(today);
    let year_end = NaiveDate::from_ymd_opt(today.year(), 12, 31).unwrap_or(today);

    let latest_id = tasks.iter().map(|t| t.id).max().unwrap_or(0);
    let mut out = HashMap::with_capacity(tasks.len());
    for task in tasks {
        let is_blocked = blocked_by_other.get(&task.uuid).copied().unwrap_or(false);
        let is_blocking = blocking.contains(&task.uuid);

        let mut vtags: BTreeSet<String> = BTreeSet::new();
        match task.status {
            TaskStatus::Pending => {
                vtags.insert("PENDING".into());
            }
            TaskStatus::Completed => {
                vtags.insert("COMPLETED".into());
            }
            TaskStatus::Deleted => {
                vtags.insert("DELETED".into());
            }
            TaskStatus::Waiting => {
                vtags.insert("WAITING".into());
            }
            TaskStatus::Recurring => {}
        }
        if task.start.is_some() {
            vtags.insert("ACTIVE".into());
        }
        if !task.annotations.is_empty() {
            vtags.insert("ANNOTATED".into());
        }
        if !task.tags.is_empty() {
            vtags.insert("TAGGED".into());
        }
        if task.project.is_some() {
            vtags.insert("PROJECT".into());
        }
        if task.priority.is_some() {
            vtags.insert("PRIORITY".into());
        }
        if !task.udas.is_empty() {
            vtags.insert("UDA".into());
        }
        if task.scheduled.is_some() {
            vtags.insert("SCHEDULED".into());
        }
        if task.until.is_some() {
            vtags.insert("UNTIL".into());
        }
        if task.mask.is_some() {
            vtags.insert("PARENT".into());
            vtags.insert("TEMPLATE".into());
        }
        if task.parent.is_some() {
            vtags.insert("CHILD".into());
            vtags.insert("INSTANCE".into());
        }
        if is_blocked {
            vtags.insert("BLOCKED".into());
        } else {
            vtags.insert("UNBLOCKED".into());
        }
        if is_blocking {
            vtags.insert("BLOCKING".into());
        }
        if task.id == latest_id {
            vtags.insert("LATEST".into());
        }

        let due_dt = parse_stored(&task.due);
        let scheduled_dt = parse_stored(&task.scheduled);
        let wait_dt = parse_stored(&task.wait);
        let active_status = !matches!(task.status, TaskStatus::Completed | TaskStatus::Deleted);

        let is_ready = task.status == TaskStatus::Pending
            && !is_blocked
            && scheduled_dt.map(|d| d < now).unwrap_or(true)
            && wait_dt.map(|d| d <= now).unwrap_or(true);
        if is_ready {
            vtags.insert("READY".into());
        }

        if active_status {
            if let Some(due) = due_dt {
                if task.status != TaskStatus::Recurring && due < now {
                    vtags.insert("OVERDUE".into());
                }
                let due_date = local_date_of(due, ctx);
                if due_date == today {
                    vtags.insert("DUETODAY".into());
                    vtags.insert("TODAY".into());
                } else if due_date == today - Duration::days(1) {
                    vtags.insert("YESTERDAY".into());
                } else if due_date == today + Duration::days(1) {
                    vtags.insert("TOMORROW".into());
                }
                if due_date >= today && due_date < today + Duration::days(7) {
                    vtags.insert("DUE".into());
                }
                if due_date >= week_start && due_date <= week_end {
                    vtags.insert("WEEK".into());
                }
                if due_date >= month_start && due_date <= month_end {
                    vtags.insert("MONTH".into());
                }
                if due_date >= quarter_start && due_date <= quarter_end {
                    vtags.insert("QUARTER".into());
                }
                if due_date >= year_start && due_date <= year_end {
                    vtags.insert("YEAR".into());
                }
            }
        }

        let urgency = calculate_urgency(
            task,
            is_blocked,
            is_blocking,
            due_dt,
            scheduled_dt,
            now,
            urgency_config,
        );
        out.insert(
            task.uuid,
            Computed {
                urgency,
                virtual_tags: vtags.into_iter().collect(),
                is_blocked,
                is_blocking,
                is_ready,
            },
        );
    }
    if urgency_config.inherit {
        let base: HashMap<Uuid, f64> = out.iter().map(|(uuid, c)| (*uuid, c.urgency)).collect();
        let mut resolved: HashMap<Uuid, f64> = HashMap::new();
        let mut visiting: HashSet<Uuid> = HashSet::new();
        let blocking_uuids: Vec<Uuid> = blocking.iter().copied().collect();
        for uuid in blocking_uuids {
            let value = resolve_inherited_urgency(
                uuid,
                &base,
                &blocked_tasks,
                &mut resolved,
                &mut visiting,
            );
            if let Some(computed) = out.get_mut(&uuid) {
                computed.urgency = round_urgency(value);
            }
        }
    }
    out
}

fn resolve_inherited_urgency(
    uuid: Uuid,
    base: &HashMap<Uuid, f64>,
    blocked_tasks: &HashMap<Uuid, Vec<Uuid>>,
    resolved: &mut HashMap<Uuid, f64>,
    visiting: &mut HashSet<Uuid>,
) -> f64 {
    if let Some(value) = resolved.get(&uuid) {
        return *value;
    }
    let own = base.get(&uuid).copied().unwrap_or(0.0);
    let Some(children) = blocked_tasks.get(&uuid) else {
        return own;
    };
    if !visiting.insert(uuid) {
        return own;
    }
    let mut inherited = f64::NEG_INFINITY;
    for child in children {
        let child_value =
            resolve_inherited_urgency(*child, base, blocked_tasks, resolved, visiting);
        inherited = inherited.max(child_value);
    }
    visiting.remove(&uuid);
    let mut value = own.max(inherited);
    // Taskwarrior adds a small offset so blocking tasks sort above the tasks
    // that inherit their urgency.
    if own <= value {
        value += 0.01;
    }
    resolved.insert(uuid, value);
    value
}

fn round_urgency(value: f64) -> f64 {
    (value * 100_000.0).round() / 100_000.0
}

pub fn now_string(ctx: &TimeContext) -> String {
    format_utc(ctx.now)
}
