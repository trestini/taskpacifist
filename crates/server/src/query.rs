use axum::http::HeaderMap;
use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use taskpacifist_api::{
    CountResult, ExportQuery, Filter, ReportInfo, TaskExport, TaskQuery, TaskQueryResult,
};
use taskpacifist_core::{
    Computed, FilterExpression, LogicOp, Task, TimeContext, compute_all_with_config,
    eval_filter_with_case, format_compact, parse_filter, parse_sort, sort_tasks,
};
use turso::Connection;
use uuid::Uuid;

use crate::config::{
    ReportDef, apply_overrides, get_report, load_effective_config, recurrence_settings,
    report_names, report_to_api, search_case_sensitive, urgency_config,
};
use crate::error::ApiError;
use crate::state::{AppState, config_timezone};

pub const DEFAULT_LIMIT: u32 = 100;
pub const MAX_LIMIT: u32 = 1000;

pub struct Resolved {
    pub tasks: Vec<Task>,
    pub computed: std::collections::HashMap<Uuid, Computed>,
    pub ctx: TimeContext,
    report: Option<ReportInfo>,
}

fn strip_filter_limit(filter: &str) -> String {
    filter
        .split_whitespace()
        .filter(|token| !token.to_ascii_lowercase().starts_with("limit:"))
        .collect::<Vec<_>>()
        .join(" ")
}

async fn resolve_context_filter(
    conn: &Connection,
    profile: &str,
    context: Option<&str>,
) -> Result<Option<FilterExpression>, ApiError> {
    let name = match context {
        None | Some("auto") => crate::db::get_active_context(conn, profile).await?,
        Some("none") => None,
        Some(other) => Some(other.to_string()),
    };
    let Some(name) = name else {
        return Ok(None);
    };
    let stored = crate::db::load_context(conn, profile, &name)
        .await?
        .ok_or_else(|| {
            ApiError::validation_field(
                "context",
                "unknown_context",
                format!("context '{name}' is not defined"),
            )
        })?;
    let filter: Filter = serde_json::from_str(&stored.filter)
        .map_err(|e| ApiError::internal(format!("invalid stored context filter: {e}")))?;
    let expr = filter
        .to_expression()
        .map_err(|e| ApiError::internal(format!("invalid stored context filter: {e}")))?;
    Ok(Some(expr))
}

async fn resolve_tasks(
    state: &AppState,
    conn: &Connection,
    headers: &HeaderMap,
    profile: &str,
    filter: Option<&Filter>,
    report_name: Option<&str>,
    context: Option<&str>,
    sort_override: Option<&str>,
    rc_pairs: &[(String, String)],
) -> Result<Resolved, ApiError> {
    let mut snapshot = load_effective_config(conn, profile).await?;
    apply_overrides(&mut snapshot.values, rc_pairs);

    let ctx = state.time_context(headers, config_timezone(&snapshot.values))?;

    let mut filter_parts: Vec<FilterExpression> = Vec::new();
    if let Some(expr) = resolve_context_filter(conn, profile, context).await? {
        filter_parts.push(expr);
    }
    let mut sort_spec: Option<String> = sort_override.map(str::to_string);
    let mut report_api: Option<ReportInfo> = None;

    if let Some(name) = report_name {
        let def: ReportDef = get_report(&snapshot.values, name)
            .ok_or_else(|| ApiError::not_found(format!("report '{name}' is not defined")))?;
        if let Some(report_filter) = &def.filter {
            let sanitized = strip_filter_limit(report_filter);
            let expr = parse_filter(&sanitized).map_err(|e| {
                ApiError::internal(format!(
                    "invalid filter configured for report '{name}': {e}"
                ))
            })?;
            filter_parts.push(expr);
        }
        if sort_spec.is_none() {
            sort_spec = def.sort.clone();
        }
        report_api = Some(report_to_api(&def));
    }

    if let Some(filter) = filter {
        let expr = filter
            .to_expression()
            .map_err(|e| ApiError::validation_field("filter", "invalid_filter", e))?;
        filter_parts.push(expr);
    }

    let combined = match filter_parts.len() {
        0 => FilterExpression::Logic {
            op: LogicOp::And,
            terms: Vec::new(),
        },
        1 => filter_parts.pop().expect("one filter"),
        _ => FilterExpression::Logic {
            op: LogicOp::And,
            terms: filter_parts,
        },
    };

    let mut all_tasks = crate::db::load_tasks(conn, profile).await?;
    let recurrence = recurrence_settings(&snapshot.values);
    if recurrence.enabled && recurrence.gc {
        let hooks = crate::hooks::Hooks::from_request(state, headers, &snapshot.values, "list");
        crate::db::refresh_recurrence(
            conn,
            profile,
            &mut all_tasks,
            &ctx,
            recurrence.limit,
            Some(&hooks),
        )
        .await?;
    }
    taskpacifist_core::refresh_waiting(&mut all_tasks, ctx.now);
    let urgency_config = urgency_config(&snapshot.values);
    let computed = compute_all_with_config(&all_tasks, &ctx, &urgency_config);
    let case_sensitive = search_case_sensitive(&snapshot.values);
    let mut filtered: Vec<Task> = all_tasks
        .into_iter()
        .filter(|t| {
            computed
                .get(&t.uuid)
                .map(|c| eval_filter_with_case(&combined, t, c, &ctx, case_sensitive))
                .unwrap_or(false)
        })
        .collect();

    let sort_spec = sort_spec.unwrap_or_else(|| "id+".to_string());
    let sort_fields = parse_sort(&sort_spec);
    sort_tasks(&mut filtered, &computed, &sort_fields);

    Ok(Resolved {
        tasks: filtered,
        computed,
        ctx,
        report: report_api,
    })
}

pub async fn select_for_action(
    state: &AppState,
    conn: &Connection,
    headers: &HeaderMap,
    profile: &str,
    filter: &Filter,
    context: Option<&str>,
    rc_pairs: &[(String, String)],
) -> Result<Resolved, ApiError> {
    resolve_tasks(
        state,
        conn,
        headers,
        profile,
        Some(filter),
        None,
        context,
        None,
        rc_pairs,
    )
    .await
}

fn parse_cursor(cursor: Option<&str>) -> Result<usize, ApiError> {
    match cursor {
        None => Ok(0),
        Some(c) => c
            .strip_prefix("o:")
            .and_then(|n| n.parse::<usize>().ok())
            .ok_or_else(|| {
                ApiError::validation_field("cursor", "invalid_cursor", "cursor is not valid")
            }),
    }
}

pub async fn run_task_query(
    state: &AppState,
    conn: &Connection,
    headers: &HeaderMap,
    profile: &str,
    query: &TaskQuery,
    rc_pairs: &[(String, String)],
) -> Result<TaskQueryResult, ApiError> {
    let resolved = resolve_tasks(
        state,
        conn,
        headers,
        profile,
        query.filter.as_ref(),
        query.report.as_deref(),
        query.context.as_deref(),
        query.sort.as_deref(),
        rc_pairs,
    )
    .await?;

    let total = resolved.tasks.len() as i64;
    let offset = parse_cursor(query.cursor.as_deref())?;
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT);
    let limit = if limit == 0 {
        MAX_LIMIT
    } else {
        limit.min(MAX_LIMIT)
    } as usize;

    let end = (offset + limit).min(resolved.tasks.len());
    let start = offset.min(resolved.tasks.len());
    let slice = &resolved.tasks[start..end];

    let tasks = slice
        .iter()
        .map(|t| {
            let computed = resolved.computed.get(&t.uuid).cloned().unwrap_or(Computed {
                urgency: 0.0,
                virtual_tags: Vec::new(),
                is_blocked: false,
                is_blocking: false,
                is_ready: false,
            });
            taskpacifist_api::Task::from_domain(t, &computed)
        })
        .collect();

    let next_cursor = if end < resolved.tasks.len() {
        Some(format!("o:{end}"))
    } else {
        None
    };

    Ok(TaskQueryResult {
        tasks,
        total,
        next_cursor,
        report: resolved.report,
    })
}

pub async fn run_count_query(
    state: &AppState,
    conn: &Connection,
    headers: &HeaderMap,
    profile: &str,
    query: &TaskQuery,
    rc_pairs: &[(String, String)],
) -> Result<CountResult, ApiError> {
    let resolved = resolve_tasks(
        state,
        conn,
        headers,
        profile,
        query.filter.as_ref(),
        query.report.as_deref(),
        query.context.as_deref(),
        None,
        rc_pairs,
    )
    .await?;
    Ok(CountResult {
        count: resolved.tasks.len() as i64,
    })
}

fn compact_date(value: &Option<String>) -> Option<String> {
    value
        .as_deref()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| format_compact(d.with_timezone(&Utc)))
}

fn insert_opt(map: &mut Map<String, Value>, key: &str, value: Option<String>) {
    if let Some(v) = value {
        map.insert(key.to_string(), Value::String(v));
    }
}

pub fn to_export_task(task: &Task, computed: &Computed) -> TaskExport {
    let mut fields = Map::new();
    insert_opt(&mut fields, "project", task.project.clone());
    insert_opt(&mut fields, "priority", task.priority.clone());
    insert_opt(&mut fields, "due", compact_date(&task.due));
    insert_opt(&mut fields, "scheduled", compact_date(&task.scheduled));
    insert_opt(&mut fields, "wait", compact_date(&task.wait));
    insert_opt(&mut fields, "until", compact_date(&task.until));
    insert_opt(
        &mut fields,
        "entry",
        compact_date(&Some(task.entry.clone())),
    );
    insert_opt(
        &mut fields,
        "modified",
        compact_date(&Some(task.modified.clone())),
    );
    insert_opt(&mut fields, "start", compact_date(&task.start));
    insert_opt(&mut fields, "end", compact_date(&task.end));
    insert_opt(&mut fields, "recur", task.recur.clone());
    insert_opt(&mut fields, "rtype", task.rtype.clone());
    insert_opt(&mut fields, "mask", task.mask.clone());
    if let Some(imask) = task.imask {
        fields.insert("imask".into(), Value::Number(imask.into()));
    }
    insert_opt(&mut fields, "parent", task.parent.map(|u| u.to_string()));
    if !task.tags.is_empty() {
        fields.insert(
            "tags".to_string(),
            Value::Array(task.tags.iter().cloned().map(Value::String).collect()),
        );
    }
    if !task.annotations.is_empty() {
        let annotations = task
            .annotations
            .iter()
            .map(|a| {
                let mut obj = Map::new();
                if let Some(entry) = compact_date(&Some(a.entry.clone())) {
                    obj.insert("entry".into(), Value::String(entry));
                }
                obj.insert("description".into(), Value::String(a.description.clone()));
                Value::Object(obj)
            })
            .collect();
        fields.insert("annotations".to_string(), Value::Array(annotations));
    }
    if !task.depends.is_empty() {
        fields.insert(
            "depends".to_string(),
            Value::Array(
                task.depends
                    .iter()
                    .map(|u| Value::String(u.to_string()))
                    .collect(),
            ),
        );
    }
    if let Some(n) = serde_json::Number::from_f64(computed.urgency) {
        fields.insert("urgency".into(), Value::Number(n));
    }
    for (k, v) in &task.udas {
        fields.insert(k.clone(), v.clone());
    }

    let export_id = if matches!(
        task.status,
        taskpacifist_core::TaskStatus::Completed | taskpacifist_core::TaskStatus::Deleted
    ) {
        0
    } else {
        task.id
    };
    TaskExport {
        id: export_id,
        uuid: task.uuid.to_string(),
        description: task.description.clone(),
        // Taskwarrior 3 stores waiting tasks as pending with a future wait.
        status: if task.status == taskpacifist_core::TaskStatus::Waiting {
            taskpacifist_core::TaskStatus::Pending
        } else {
            task.status
        },
        fields,
    }
}

pub async fn run_export_query(
    state: &AppState,
    conn: &Connection,
    headers: &HeaderMap,
    profile: &str,
    query: &ExportQuery,
    rc_pairs: &[(String, String)],
) -> Result<Vec<TaskExport>, ApiError> {
    let resolved = resolve_tasks(
        state,
        conn,
        headers,
        profile,
        query.filter.as_ref(),
        query.report.as_deref(),
        query.context.as_deref(),
        query.sort.as_deref(),
        rc_pairs,
    )
    .await?;
    let limit = query.limit.unwrap_or(0) as usize;
    let iter = resolved.tasks.iter().take(if limit == 0 {
        resolved.tasks.len()
    } else {
        limit
    });
    let out = iter
        .map(|t| {
            let computed = resolved.computed.get(&t.uuid).cloned().unwrap_or(Computed {
                urgency: 0.0,
                virtual_tags: Vec::new(),
                is_blocked: false,
                is_blocking: false,
                is_ready: false,
            });
            to_export_task(t, &computed)
        })
        .collect();
    let _ = resolved.ctx;
    Ok(out)
}

pub async fn list_reports(conn: &Connection, profile: &str) -> Result<Vec<ReportInfo>, ApiError> {
    let snapshot = load_effective_config(conn, profile).await?;
    let mut reports = Vec::new();
    for name in report_names(&snapshot.values) {
        if let Some(def) = get_report(&snapshot.values, &name) {
            reports.push(report_to_api(&def));
        }
    }
    Ok(reports)
}
