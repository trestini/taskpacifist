use chrono::{DateTime, Local, Timelike, Utc};
use taskpacifist_api::{ReportColumn, Task};

fn format_date(raw: &str) -> String {
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        let local = dt.with_timezone(&Utc).with_timezone(&Local);
        if local.hour() == 0 && local.minute() == 0 && local.second() == 0 {
            local.format("%Y-%m-%d").to_string()
        } else {
            local.format("%Y-%m-%d %H:%M").to_string()
        }
    } else if raw.len() == 16 {
        raw.to_string()
    } else {
        raw.to_string()
    }
}

fn opt(value: &Option<String>) -> String {
    value.clone().unwrap_or_default()
}

pub fn column_value(task: &Task, column: &str) -> String {
    match column.to_ascii_lowercase().as_str() {
        "id" => task.id.to_string(),
        "uuid" => task.uuid.clone(),
        "description" => task.description.clone(),
        "status" => task.status.as_str().to_string(),
        "project" => opt(&task.project),
        "priority" => opt(&task.priority),
        "due" => task.due.as_deref().map(format_date).unwrap_or_default(),
        "scheduled" => task
            .scheduled
            .as_deref()
            .map(format_date)
            .unwrap_or_default(),
        "wait" => task.wait.as_deref().map(format_date).unwrap_or_default(),
        "until" => task.until.as_deref().map(format_date).unwrap_or_default(),
        "entry" => format_date(&task.entry),
        "modified" => format_date(&task.modified),
        "start" => task.start.as_deref().map(format_date).unwrap_or_default(),
        "end" => task.end.as_deref().map(format_date).unwrap_or_default(),
        "urgency" => format!("{:.2}", task.urgency),
        "recur" => opt(&task.recur),
        "rtype" => opt(&task.rtype),
        "mask" => opt(&task.mask),
        "imask" => task.imask.map(|i| i.to_string()).unwrap_or_default(),
        "parent" => opt(&task.parent),
        "tags" => task.tags.join(","),
        "depends" => task.depends.join(","),
        "annotations" => task
            .annotations
            .iter()
            .map(|a| a.description.clone())
            .collect::<Vec<_>>()
            .join(" | "),
        "virtualtags" => task.virtual_tags.join(","),
        _ => task
            .udas
            .get(column)
            .map(|v| match v {
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .unwrap_or_default(),
    }
}

fn is_numeric_column(column: &str) -> bool {
    matches!(column.to_ascii_lowercase().as_str(), "id" | "urgency")
}

pub fn render_rows(headers: &[String], rows: &[Vec<String>], right_align: &[bool]) -> String {
    if headers.is_empty() {
        return String::new();
    }
    let col_count = headers.len();
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (i, cell) in row.iter().enumerate().take(col_count) {
            widths[i] = widths[i].max(cell.chars().count());
        }
    }
    let mut out = String::new();
    let format_row = |cells: &[String], widths: &[usize], out: &mut String| {
        for i in 0..col_count {
            if i > 0 {
                out.push_str("  ");
            }
            let cell = cells.get(i).map(String::as_str).unwrap_or("");
            let width = widths[i];
            if right_align.get(i).copied().unwrap_or(false) {
                out.push_str(&format!("{:>width$}", cell, width = width));
            } else {
                out.push_str(&format!("{:<width$}", cell, width = width));
            }
        }
        out.push('\n');
    };
    format_row(headers, &widths, &mut out);
    for row in rows {
        format_row(row, &widths, &mut out);
    }
    out
}

pub fn render_task_table(tasks: &[Task], columns: &[ReportColumn]) -> String {
    if tasks.is_empty() {
        return "No matches.\n".to_string();
    }
    let columns: Vec<ReportColumn> = if columns.is_empty() {
        ["id", "project", "priority", "due", "description"]
            .iter()
            .map(|name| ReportColumn {
                name: (*name).to_string(),
                label: None,
                format: None,
                width: None,
            })
            .collect()
    } else {
        columns.to_vec()
    };

    let headers: Vec<String> = columns
        .iter()
        .map(|c| {
            c.label
                .clone()
                .unwrap_or_else(|| default_label(&c.name).to_string())
        })
        .collect();
    let right_align: Vec<bool> = columns.iter().map(|c| is_numeric_column(&c.name)).collect();
    let rows: Vec<Vec<String>> = tasks
        .iter()
        .map(|task| {
            columns
                .iter()
                .map(|c| column_value(task, &c.name))
                .collect()
        })
        .collect();
    let mut out = render_rows(&headers, &rows, &right_align);
    out.push('\n');
    if tasks.len() == 1 {
        out.push_str("1 task\n");
    } else {
        out.push_str(&format!("{} tasks\n", tasks.len()));
    }
    out
}

fn default_label(name: &str) -> &str {
    match name.to_ascii_lowercase().as_str() {
        "id" => "ID",
        "description" => "Description",
        "project" => "Project",
        "priority" => "Pri",
        "due" => "Due",
        "wait" => "Wait",
        "scheduled" => "Sched",
        "until" => "Until",
        "start" => "Start",
        "end" => "End",
        "entry" => "Age",
        "modified" => "Modified",
        "urgency" => "Urg",
        "status" => "Status",
        "tags" => "Tags",
        "recur" => "Recur",
        "uuid" => "UUID",
        _ => name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use taskpacifist_api::Status;

    fn task() -> Task {
        Task {
            uuid: "8a3a6a2c-3f4e-4a7c-9b1a-2f6d1b1a9c10".into(),
            id: 1,
            description: "Write CLI".into(),
            status: Status::Pending,
            project: Some("Work".into()),
            priority: Some("H".into()),
            due: Some("2026-12-20T00:00:00Z".into()),
            scheduled: None,
            wait: None,
            until: None,
            entry: "2026-12-18T00:00:00Z".into(),
            modified: "2026-12-18T00:00:00Z".into(),
            start: None,
            end: None,
            recur: None,
            rtype: None,
            mask: None,
            imask: None,
            parent: None,
            tags: vec!["next".into()],
            annotations: vec![],
            depends: vec![],
            udas: Default::default(),
            urgency: 26.6,
            virtual_tags: vec!["PENDING".into()],
            is_blocked: false,
            is_blocking: false,
            is_ready: true,
            revision: 1,
        }
    }

    #[test]
    fn renders_task_table_with_headers_and_footer() {
        let columns = vec![
            ReportColumn {
                name: "id".into(),
                label: Some("ID".into()),
                format: None,
                width: None,
            },
            ReportColumn {
                name: "description".into(),
                label: Some("Description".into()),
                format: None,
                width: None,
            },
        ];
        let out = render_task_table(&[task()], &columns);
        assert!(out.contains("ID  Description"));
        assert!(out.contains(" 1  Write CLI"));
        assert!(out.ends_with("1 task\n"));
    }

    #[test]
    fn renders_empty_table() {
        assert_eq!(render_task_table(&[], &[]), "No matches.\n");
    }
}
