use std::collections::{BTreeMap, HashMap};
use std::io::IsTerminal;

use chrono::{DateTime, Datelike, Local, Timelike, Utc};
use taskpacifist_api::{ReportColumn, Status, Task};

pub type ConfigMap = BTreeMap<String, String>;

fn cfg<'a>(config: &'a ConfigMap, key: &str) -> Option<&'a str> {
    config.get(key).map(String::as_str)
}

pub fn cfg_bool(config: &ConfigMap, key: &str, default: bool) -> bool {
    cfg(config, key)
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on" | "y"
            )
        })
        .unwrap_or(default)
}

fn cfg_nonempty<'a>(config: &'a ConfigMap, key: &str) -> Option<&'a str> {
    cfg(config, key).filter(|v| !v.trim().is_empty())
}

fn parse_date(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

fn format_datetime(dt: DateTime<Utc>, format: &str) -> String {
    let local = dt.with_timezone(&Local);
    let mut out = String::new();
    for ch in format.chars() {
        match ch {
            'Y' => out.push_str(&format!("{:04}", local.year())),
            'M' => out.push_str(&format!("{:02}", local.month())),
            'D' => out.push_str(&format!("{:02}", local.day())),
            'H' => out.push_str(&format!("{:02}", local.hour())),
            'N' => out.push_str(&format!("{:02}", local.minute())),
            'S' => out.push_str(&format!("{:02}", local.second())),
            other => out.push(other),
        }
    }
    out
}

fn dateformat_for(config: &ConfigMap, report_name: &str) -> String {
    cfg_nonempty(config, &format!("report.{report_name}.dateformat"))
        .or_else(|| cfg_nonempty(config, "dateformat.report"))
        .or_else(|| cfg_nonempty(config, "dateformat"))
        .unwrap_or("Y-M-D")
        .to_string()
}

fn annotation_dateformat(config: &ConfigMap) -> String {
    cfg_nonempty(config, "dateformat.annotation")
        .or_else(|| cfg_nonempty(config, "dateformat"))
        .unwrap_or("Y-M-D")
        .to_string()
}

pub fn format_vague(seconds: i64) -> String {
    let a = seconds.abs();
    if a == 0 {
        return "-".to_string();
    }
    if a < 60 {
        format!("{a}s")
    } else if a < 3600 {
        format!("{}min", a / 60)
    } else if a < 86400 {
        format!("{}h", a / 3600)
    } else {
        let days = a / 86400;
        if days < 14 {
            format!("{days}d")
        } else if days < 365 {
            format!("{}w", days / 7)
        } else {
            format!("{:.1}y", days as f64 / 365.0)
        }
    }
}

pub fn format_real(value: f64) -> String {
    if value == 0.0 {
        return "0".to_string();
    }
    let abs = value.abs();
    let digits_before = abs.log10().floor() as i32 + 1;
    let decimals = (3 - digits_before).max(0) as usize;
    let text = format!("{value:.decimals$}");
    if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        text
    }
}

fn format_date_style(raw: &str, style: &str, now: DateTime<Utc>, dateformat: &str) -> String {
    let Some(dt) = parse_date(raw) else {
        return if style == "formatted" || style == "default" {
            raw.to_string()
        } else {
            String::new()
        };
    };
    match style {
        "formatted" | "default" => format_datetime(dt, dateformat),
        "iso" => dt.format("%Y%m%dT%H%M%SZ").to_string(),
        "epoch" => dt.timestamp().to_string(),
        "julian" => {
            let julian = dt.timestamp() as f64 / 86400.0 + 2440587.5;
            format!("{julian:.12}")
        }
        "age" => {
            let delta = (now - dt).num_seconds();
            if delta >= 0 {
                format_vague(delta)
            } else {
                format!("-{}", format_vague(-delta))
            }
        }
        "relative" | "countdown" => {
            let delta = (dt - now).num_seconds();
            if delta >= 0 {
                format_vague(delta)
            } else {
                format!("-{}", format_vague(-delta))
            }
        }
        "remaining" => {
            let delta = (dt - now).num_seconds();
            if delta > 0 {
                format_vague(delta)
            } else {
                String::new()
            }
        }
        _ => format_datetime(dt, dateformat),
    }
}

fn split_column(column: &str) -> (&str, Option<&str>) {
    match column.split_once('.') {
        Some((base, style)) if !base.is_empty() && !style.is_empty() => (base, Some(style)),
        _ => (column, None),
    }
}

fn status_long(status: Status) -> &'static str {
    match status {
        Status::Pending => "Pending",
        Status::Completed => "Completed",
        Status::Deleted => "Deleted",
        Status::Waiting => "Waiting",
        Status::Recurring => "Recurring",
    }
}

fn status_short(status: Status) -> &'static str {
    match status {
        Status::Pending => "P",
        Status::Completed => "C",
        Status::Deleted => "D",
        Status::Waiting => "W",
        Status::Recurring => "R",
    }
}

pub fn column_value(task: &Task, column: &str) -> String {
    column_value_with(
        task,
        column,
        &ConfigMap::new(),
        "list",
        &HashMap::new(),
        Utc::now(),
    )
}

fn column_value_with(
    task: &Task,
    column: &str,
    config: &ConfigMap,
    report_name: &str,
    id_by_uuid: &HashMap<String, i64>,
    now: DateTime<Utc>,
) -> String {
    let (base_raw, style_opt) = split_column(column);
    let base = base_raw.to_ascii_lowercase();
    let style = style_opt.unwrap_or("default");
    let dateformat = dateformat_for(config, report_name);
    let opt = |value: &Option<String>| value.clone().unwrap_or_default();
    match base.as_str() {
        "id" => task.id.to_string(),
        "uuid" => match style {
            "short" => task.uuid.chars().take(8).collect(),
            _ => task.uuid.clone(),
        },
        "description" => {
            let annotation_format = annotation_dateformat(config);
            let annotations = || {
                task.annotations.iter().map(|a| {
                    let date = parse_date(&a.entry)
                        .map(|dt| format_datetime(dt, &annotation_format))
                        .unwrap_or_else(|| a.entry.clone());
                    (date, a.description.clone())
                })
            };
            match style {
                "desc" => task.description.clone(),
                "count" => {
                    if task.annotations.is_empty() {
                        task.description.clone()
                    } else {
                        format!("{} [{}]", task.description, task.annotations.len())
                    }
                }
                "truncated" | "truncated_count" => {
                    let count_suffix = if style == "truncated_count" && !task.annotations.is_empty()
                    {
                        format!(" [{}]", task.annotations.len())
                    } else {
                        String::new()
                    };
                    let max = 20usize.saturating_sub(count_suffix.len());
                    if task.description.chars().count() > max {
                        let prefix: String = task
                            .description
                            .chars()
                            .take(max.saturating_sub(3))
                            .collect();
                        format!("{prefix}...{count_suffix}")
                    } else {
                        format!("{}{count_suffix}", task.description)
                    }
                }
                "oneline" => {
                    let mut text = task.description.clone();
                    for (date, description) in annotations() {
                        text.push(' ');
                        text.push_str(&date);
                        text.push(' ');
                        text.push_str(&description);
                    }
                    text
                }
                _ => {
                    let indent = cfg(config, "indent.annotation")
                        .and_then(|v| v.parse::<usize>().ok())
                        .unwrap_or(2);
                    let mut text = task.description.clone();
                    for (date, description) in annotations() {
                        text.push('\n');
                        text.push_str(&" ".repeat(indent));
                        text.push_str(&date);
                        text.push(' ');
                        text.push_str(&description);
                    }
                    text
                }
            }
        }
        "status" => match style {
            "short" => status_short(task.status).to_string(),
            _ => status_long(task.status).to_string(),
        },
        "project" => match style {
            "parent" => task
                .project
                .as_deref()
                .map(|p| p.split('.').next().unwrap_or(p).to_string())
                .unwrap_or_default(),
            "indented" => task
                .project
                .as_deref()
                .map(|p| p.replace('.', "  ."))
                .unwrap_or_default(),
            _ => opt(&task.project),
        },
        "priority" => match style {
            "indicator" => {
                if task.priority.is_some() {
                    "!".to_string()
                } else {
                    String::new()
                }
            }
            _ => opt(&task.priority),
        },
        "due" => task
            .due
            .as_deref()
            .map(|raw| format_date_style(raw, style, now, &dateformat))
            .unwrap_or_default(),
        "scheduled" => task
            .scheduled
            .as_deref()
            .map(|raw| format_date_style(raw, style, now, &dateformat))
            .unwrap_or_default(),
        "wait" => task
            .wait
            .as_deref()
            .map(|raw| format_date_style(raw, style, now, &dateformat))
            .unwrap_or_default(),
        "until" => task
            .until
            .as_deref()
            .map(|raw| format_date_style(raw, style, now, &dateformat))
            .unwrap_or_default(),
        "entry" => format_date_style(&task.entry, style, now, &dateformat),
        "modified" => format_date_style(&task.modified, style, now, &dateformat),
        "start" => match style {
            "active" => {
                if task.start.is_some() && task.end.is_none() {
                    cfg_nonempty(config, "active.indicator")
                        .map(str::to_string)
                        .unwrap_or_else(|| "*".to_string())
                } else {
                    String::new()
                }
            }
            _ => task
                .start
                .as_deref()
                .map(|raw| format_date_style(raw, style, now, &dateformat))
                .unwrap_or_default(),
        },
        "end" => task
            .end
            .as_deref()
            .map(|raw| format_date_style(raw, style, now, &dateformat))
            .unwrap_or_default(),
        "urgency" => match style {
            "integer" => format!("{}", task.urgency.trunc() as i64),
            _ => format_real(task.urgency),
        },
        "recur" => match style {
            "indicator" => {
                if task.recur.is_some() {
                    "R".to_string()
                } else {
                    String::new()
                }
            }
            _ => opt(&task.recur),
        },
        "rtype" => match style {
            "indicator" => {
                if task.rtype.as_deref() == Some("chained") {
                    "C".to_string()
                } else {
                    String::new()
                }
            }
            _ => opt(&task.rtype),
        },
        "mask" => opt(&task.mask),
        "imask" => task.imask.map(|i| i.to_string()).unwrap_or_default(),
        "parent" | "template" => match style {
            "short" => task
                .parent
                .as_deref()
                .map(|p| p.chars().take(8).collect())
                .unwrap_or_default(),
            _ => opt(&task.parent),
        },
        "tags" => {
            let mut tags = task.tags.clone();
            tags.sort();
            match style {
                "count" => {
                    if tags.is_empty() {
                        String::new()
                    } else {
                        format!("[{}]", tags.len())
                    }
                }
                "indicator" => {
                    if tags.is_empty() {
                        String::new()
                    } else {
                        cfg_nonempty(config, "tag.indicator")
                            .map(str::to_string)
                            .unwrap_or_else(|| "+".to_string())
                    }
                }
                _ => tags.join(" "),
            }
        }
        "depends" => match style {
            "count" => {
                if task.depends.is_empty() {
                    String::new()
                } else {
                    format!("[{}]", task.depends.len())
                }
            }
            "indicator" => {
                if task.depends.is_empty() {
                    String::new()
                } else {
                    cfg_nonempty(config, "dependency.indicator")
                        .map(str::to_string)
                        .unwrap_or_else(|| "D".to_string())
                }
            }
            _ => {
                let mut ids: Vec<String> = task
                    .depends
                    .iter()
                    .map(|uuid| {
                        id_by_uuid
                            .get(uuid)
                            .map(|id| id.to_string())
                            .unwrap_or_else(|| uuid.chars().take(8).collect())
                    })
                    .collect();
                ids.sort_by(|a, b| {
                    a.parse::<i64>()
                        .ok()
                        .cmp(&b.parse::<i64>().ok())
                        .then_with(|| a.cmp(b))
                });
                ids.join(" ")
            }
        },
        "annotations" => task
            .annotations
            .iter()
            .map(|a| a.description.clone())
            .collect::<Vec<_>>()
            .join(" | "),
        "virtualtags" => task.virtual_tags.join(","),
        _ => task
            .udas
            .get(base_raw)
            .map(|v| match v {
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .unwrap_or_default(),
    }
}

fn is_right_aligned(column: &str) -> bool {
    let (base, style) = split_column(column);
    let base = base.to_ascii_lowercase();
    let right_styles = ["age", "relative", "remaining", "countdown"];
    if matches!(
        base.as_str(),
        "due" | "scheduled" | "wait" | "until" | "entry" | "modified" | "start" | "end"
    ) && style.is_some_and(|s| right_styles.contains(&s))
    {
        return true;
    }
    if matches!(base.as_str(), "tags" | "depends") && style == Some("count") {
        return true;
    }
    matches!(base.as_str(), "id" | "urgency" | "imask")
}

fn default_label(name: &str) -> &str {
    let (base, _) = split_column(name);
    match base.to_ascii_lowercase().as_str() {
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
        "depends" => "Deps",
        "parent" => "Parent",
        "mask" => "Mask",
        "imask" => "Imask",
        _ => base,
    }
}

#[derive(Debug, Clone)]
enum TermColor {
    Basic(u8),
    Fixed(u8),
}

#[derive(Debug, Clone, Default)]
struct ColorSpec {
    fg: Option<TermColor>,
    bg: Option<TermColor>,
    bold: bool,
    underline: bool,
    reverse: bool,
}

fn parse_color_code(token: &str) -> Option<TermColor> {
    let lower = token.trim().to_ascii_lowercase();
    match lower.as_str() {
        "black" => Some(TermColor::Basic(30)),
        "red" => Some(TermColor::Basic(31)),
        "green" => Some(TermColor::Basic(32)),
        "yellow" => Some(TermColor::Basic(33)),
        "blue" => Some(TermColor::Basic(34)),
        "magenta" => Some(TermColor::Basic(35)),
        "cyan" => Some(TermColor::Basic(36)),
        "white" => Some(TermColor::Basic(37)),
        "bright" => None,
        _ => {
            if let Some(rest) = lower.strip_prefix("rgb") {
                if rest.len() == 3 {
                    let digits: Option<Vec<u32>> = rest.chars().map(|c| c.to_digit(10)).collect();
                    if let Some(d) = digits {
                        if d.iter().all(|n| *n <= 5) {
                            let index = 16 + 36 * d[0] + 6 * d[1] + d[2];
                            return Some(TermColor::Fixed(index as u8));
                        }
                    }
                }
                None
            } else if let Some(rest) = lower.strip_prefix("color") {
                rest.parse::<u8>().ok().map(TermColor::Fixed)
            } else if let Some(rest) = lower
                .strip_prefix("gray")
                .or_else(|| lower.strip_prefix("grey"))
            {
                rest.parse::<u8>()
                    .ok()
                    .map(|n| TermColor::Fixed((232u16 + n as u16).min(255) as u8))
            } else {
                None
            }
        }
    }
}

fn parse_color_spec(value: &str) -> ColorSpec {
    let mut spec = ColorSpec::default();
    let tokens: Vec<&str> = value.split_whitespace().collect();
    let mut i = 0;
    let mut expecting_bg = false;
    let mut bright = false;
    while i < tokens.len() {
        let token = tokens[i].to_ascii_lowercase();
        if token == "on" {
            expecting_bg = true;
            i += 1;
            continue;
        }
        if token == "bold" {
            spec.bold = true;
            i += 1;
            continue;
        }
        if token == "underline" {
            spec.underline = true;
            i += 1;
            continue;
        }
        if token == "reverse" || token == "inverse" {
            spec.reverse = true;
            i += 1;
            continue;
        }
        if token == "bright" {
            bright = true;
            i += 1;
            continue;
        }
        if let Some(code) = parse_color_code(tokens[i]) {
            let code = match code {
                TermColor::Basic(n) if bright => TermColor::Basic(n + 60),
                other => other,
            };
            if expecting_bg {
                spec.bg = Some(code);
            } else {
                spec.fg = Some(code);
            }
            expecting_bg = false;
        }
        i += 1;
    }
    spec
}

fn ansi_start(spec: &ColorSpec) -> String {
    let mut codes: Vec<String> = Vec::new();
    if spec.bold {
        codes.push("1".into());
    }
    if spec.underline {
        codes.push("4".into());
    }
    if spec.reverse {
        codes.push("7".into());
    }
    if let Some(fg) = &spec.fg {
        match fg {
            TermColor::Basic(n) => codes.push(n.to_string()),
            TermColor::Fixed(n) => codes.push(format!("38;5;{n}")),
        }
    }
    if let Some(bg) = &spec.bg {
        match bg {
            TermColor::Basic(n) => codes.push((n + 10).to_string()),
            TermColor::Fixed(n) => codes.push(format!("48;5;{n}")),
        }
    }
    if codes.is_empty() {
        String::new()
    } else {
        format!("\x1b[{}m", codes.join(";"))
    }
}

pub fn search_case_sensitive(config: &ConfigMap) -> bool {
    config
        .get("search.case.sensitive")
        .or_else(|| config.get("search.caseSensitive"))
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on" | "y"
            )
        })
        .unwrap_or(true)
}

pub fn colors_enabled(config: &ConfigMap) -> bool {
    let tty = std::io::stdout().is_terminal();
    let color = cfg_bool(config, "color", true);
    let force = cfg_bool(config, "_forcecolor", false);
    color && (force || tty)
}

pub fn colorize_named(config: &ConfigMap, key: &str, text: &str) -> String {
    if !colors_enabled(config) {
        return text.to_string();
    }
    let Some(value) = cfg_nonempty(config, key) else {
        return text.to_string();
    };
    let spec = parse_color_spec(value);
    let start = ansi_start(&spec);
    if start.is_empty() {
        text.to_string()
    } else {
        format!("{start}{text}\x1b[0m")
    }
}

pub fn colorize_with_spec(spec: &str, text: &str) -> String {
    let parsed = parse_color_spec(spec);
    let start = ansi_start(&parsed);
    if start.is_empty() {
        text.to_string()
    } else {
        format!("{start}{text}\x1b[0m")
    }
}

struct Colorizer<'a> {
    config: &'a ConfigMap,
}

impl<'a> Colorizer<'a> {
    fn from_config(config: &'a ConfigMap) -> Option<Self> {
        colors_enabled(config).then_some(Self { config })
    }

    fn color_value(&self, key: &str) -> Option<&str> {
        cfg_nonempty(self.config, key)
    }

    fn select_task_color(&self, task: &Task) -> Option<String> {
        let precedence = cfg_nonempty(self.config, "rule.precedence.color")
            .unwrap_or("deleted,completed,active,keyword.,tag.,project.,overdue,scheduled,due.today,due,blocked,blocking,recurring,tagged,uda.")
            .to_string();
        for raw in precedence.split(',') {
            let item = raw.trim();
            let key = match item {
                "deleted" => (task.status == Status::Deleted).then(|| "color.deleted".to_string()),
                "completed" => {
                    (task.status == Status::Completed).then(|| "color.completed".to_string())
                }
                "active" => {
                    (task.start.is_some() && task.end.is_none()).then(|| "color.active".to_string())
                }
                "keyword." => {
                    let sensitive = search_case_sensitive(self.config);
                    self.config
                        .iter()
                        .find(|(k, v)| {
                            k.strip_prefix("color.keyword.").is_some_and(|kw| {
                                if v.is_empty() || kw.is_empty() {
                                    return false;
                                }
                                let needle = if sensitive {
                                    kw.to_string()
                                } else {
                                    kw.to_lowercase()
                                };
                                let matches = |text: &str| {
                                    if sensitive {
                                        text.contains(&needle)
                                    } else {
                                        text.to_lowercase().contains(&needle)
                                    }
                                };
                                matches(&task.description)
                                    || task.annotations.iter().any(|a| matches(&a.description))
                            })
                        })
                        .map(|(k, _)| k.clone())
                }
                "tag." => {
                    let mut tags = task.tags.clone();
                    tags.sort();
                    tags.into_iter()
                        .map(|tag| format!("color.tag.{tag}"))
                        .find(|key| self.color_value(key).is_some())
                }
                "project." => match task.project.as_deref() {
                    Some(project) => {
                        let sensitive = search_case_sensitive(self.config);
                        self.config
                            .iter()
                            .find(|(k, v)| {
                                let Some(prefix) = k.strip_prefix("color.project.") else {
                                    return false;
                                };
                                if prefix.is_empty()
                                    || prefix == "none"
                                    || v.trim().is_empty()
                                    || prefix.chars().count() > project.chars().count()
                                {
                                    return false;
                                }
                                let project_prefix: String =
                                    project.chars().take(prefix.chars().count()).collect();
                                if sensitive {
                                    project_prefix == prefix
                                } else {
                                    project_prefix.eq_ignore_ascii_case(prefix)
                                }
                            })
                            .map(|(k, _)| k.clone())
                    }
                    None => self
                        .color_value("color.project.none")
                        .is_some()
                        .then(|| "color.project.none".to_string()),
                },
                "overdue" => task
                    .virtual_tags
                    .iter()
                    .any(|t| t == "OVERDUE")
                    .then(|| "color.overdue".to_string()),
                "scheduled" => task
                    .scheduled
                    .is_some()
                    .then(|| "color.scheduled".to_string()),
                "due.today" => task
                    .virtual_tags
                    .iter()
                    .any(|t| t == "DUETODAY")
                    .then(|| "color.due.today".to_string()),
                "due" => task.due.is_some().then(|| "color.due".to_string()),
                "blocked" => task.is_blocked.then(|| "color.blocked".to_string()),
                "blocking" => task.is_blocking.then(|| "color.blocking".to_string()),
                "recurring" => (task.status == Status::Recurring || task.recur.is_some())
                    .then(|| "color.recurring".to_string()),
                "tagged" => (!task.tags.is_empty()).then(|| "color.tagged".to_string()),
                "uda." => {
                    if let Some(priority) = &task.priority {
                        let key = format!("color.uda.priority.{priority}");
                        self.color_value(&key).is_some().then_some(key)
                    } else {
                        None
                    }
                }
                _ => None,
            };
            if let Some(key) = key {
                if self.color_value(&key).is_some() {
                    return Some(key);
                }
            }
        }
        None
    }

    fn row_spec(&self, task: &Task, row_index: usize) -> ColorSpec {
        let mut spec = self
            .select_task_color(task)
            .map(|key| parse_color_spec(cfg(self.config, &key).unwrap_or("")))
            .unwrap_or_default();
        if row_index % 2 == 1 {
            if let Some(alternate) = self.color_value("color.alternate") {
                let alternate = parse_color_spec(alternate);
                if spec.bg.is_none() {
                    spec.bg = alternate.bg;
                }
                if spec.fg.is_none() {
                    spec.fg = alternate.fg;
                }
                spec.bold |= alternate.bold;
                spec.underline |= alternate.underline;
                spec.reverse |= alternate.reverse;
            }
        }
        spec
    }

    fn header_style(&self) -> ColorSpec {
        let mut spec = self
            .color_value("color.header")
            .map(parse_color_spec)
            .unwrap_or_default();
        if cfg_bool(self.config, "fontunderline", true) {
            spec.underline = true;
        }
        spec
    }
}

pub fn render_rows(headers: &[String], rows: &[Vec<String>], right_align: &[bool]) -> String {
    render_rows_styled(headers, rows, right_align, &[], None, None)
}

fn render_rows_styled(
    headers: &[String],
    rows: &[Vec<String>],
    right_align: &[bool],
    row_tasks: &[&Task],
    colorizer: Option<&Colorizer>,
    break_after: Option<&[bool]>,
) -> String {
    if headers.is_empty() {
        return String::new();
    }
    let col_count = headers.len();
    fn split_lines(cell: &str) -> Vec<&str> {
        cell.split('\n').collect()
    }
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (i, cell) in row.iter().enumerate().take(col_count) {
            for line in split_lines(cell) {
                widths[i] = widths[i].max(line.chars().count());
            }
        }
    }
    let format_cells = |cells: &[Vec<&str>], line_idx: usize| -> String {
        let mut line = String::new();
        for i in 0..col_count {
            if i > 0 {
                line.push_str("  ");
            }
            let cell = cells
                .get(i)
                .and_then(|lines| lines.get(line_idx))
                .copied()
                .unwrap_or("");
            let width = widths[i];
            if right_align.get(i).copied().unwrap_or(false) {
                line.push_str(&format!("{:>width$}", cell, width = width));
            } else {
                line.push_str(&format!("{:<width$}", cell, width = width));
            }
        }
        line
    };
    let mut out = String::new();
    let header_cells: Vec<Vec<&str>> = headers.iter().map(|h| vec![h.as_str()]).collect();
    let header_line = format_cells(&header_cells, 0);
    if let Some(colorizer) = colorizer {
        let style = colorizer.header_style();
        let start = ansi_start(&style);
        if start.is_empty() {
            out.push_str(&header_line);
        } else {
            out.push_str(&start);
            out.push_str(&header_line);
            out.push_str("\x1b[0m");
        }
        out.push('\n');
    } else {
        out.push_str(&header_line);
        out.push('\n');
        let separator: Vec<String> = widths.iter().map(|w| "-".repeat(*w)).collect();
        out.push_str(&separator.join("  "));
        out.push('\n');
    }
    for (row_idx, row) in rows.iter().enumerate() {
        let cells: Vec<Vec<&str>> = row.iter().map(|cell| split_lines(cell)).collect();
        let line_count = cells.iter().map(Vec::len).max().unwrap_or(1);
        let style = colorizer
            .zip(row_tasks.get(row_idx))
            .map(|(colorizer, task)| colorizer.row_spec(task, row_idx));
        for line_idx in 0..line_count {
            let line = format_cells(&cells, line_idx);
            if let Some(style) = &style {
                let start = ansi_start(style);
                if start.is_empty() {
                    out.push_str(&line);
                } else {
                    out.push_str(&start);
                    out.push_str(&line);
                    out.push_str("\x1b[0m");
                }
            } else {
                out.push_str(&line);
            }
            out.push('\n');
        }
        if break_after.is_some_and(|flags| flags.get(row_idx).copied().unwrap_or(false)) {
            out.push('\n');
        }
    }
    out
}

pub struct RenderContext<'a> {
    pub report_name: &'a str,
    pub config: &'a ConfigMap,
    pub sort: Option<&'a str>,
    pub id_by_uuid: Option<&'a HashMap<String, i64>>,
}

pub fn render_report(tasks: &[Task], columns: &[ReportColumn], ctx: &RenderContext) -> String {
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
    let now = Utc::now();
    let local_id_map: HashMap<String, i64> = tasks
        .iter()
        .map(|task| (task.uuid.clone(), task.id))
        .collect();
    let id_by_uuid = ctx.id_by_uuid.unwrap_or(&local_id_map);
    let mut headers: Vec<String> = columns
        .iter()
        .map(|c| {
            c.label
                .clone()
                .filter(|l| !l.is_empty())
                .unwrap_or_else(|| default_label(&c.name).to_string())
        })
        .collect();
    let mut right_align: Vec<bool> = columns.iter().map(|c| is_right_aligned(&c.name)).collect();
    let mut rows: Vec<Vec<String>> = tasks
        .iter()
        .map(|task| {
            columns
                .iter()
                .map(|c| {
                    column_value_with(task, &c.name, ctx.config, ctx.report_name, id_by_uuid, now)
                })
                .collect()
        })
        .collect();
    if !cfg_bool(ctx.config, "print.empty.columns", false) && !rows.is_empty() {
        let mut keep = vec![true; columns.len()];
        for (i, keep_col) in keep.iter_mut().enumerate() {
            if rows
                .iter()
                .all(|row| row.get(i).map(|s| s.trim().is_empty()).unwrap_or(true))
            {
                *keep_col = false;
            }
        }
        if keep.iter().any(|k| *k) {
            headers = headers
                .into_iter()
                .zip(keep.iter())
                .filter(|(_, k)| **k)
                .map(|(h, _)| h)
                .collect();
            right_align = right_align
                .into_iter()
                .zip(keep.iter())
                .filter(|(_, k)| **k)
                .map(|(r, _)| r)
                .collect();
            rows = rows
                .into_iter()
                .map(|row| {
                    row.into_iter()
                        .zip(keep.iter())
                        .filter(|(_, k)| **k)
                        .map(|(cell, _)| cell)
                        .collect()
                })
                .collect();
        }
    }
    let break_after: Option<Vec<bool>> = ctx.sort.map(|sort| {
        let break_fields: Vec<&str> = sort
            .split(',')
            .filter_map(|part| {
                let trimmed = part.trim();
                let field = trimmed.strip_suffix('/')?;
                Some(field.trim_end_matches(['+', '-']))
            })
            .collect();
        if break_fields.is_empty() {
            return vec![false; tasks.len()];
        }
        let key_for = |task: &Task| -> Vec<String> {
            break_fields
                .iter()
                .map(|field| {
                    column_value_with(task, field, ctx.config, ctx.report_name, id_by_uuid, now)
                })
                .collect()
        };
        let keys: Vec<Vec<String>> = tasks.iter().map(key_for).collect();
        (0..tasks.len())
            .map(|i| i + 1 < tasks.len() && keys[i] != keys[i + 1])
            .collect()
    });
    let colorizer = Colorizer::from_config(ctx.config);
    let row_tasks: Vec<&Task> = tasks.iter().collect();
    let mut out = render_rows_styled(
        &headers,
        &rows,
        &right_align,
        &row_tasks,
        colorizer.as_ref(),
        break_after.as_deref(),
    );
    out.push('\n');
    if tasks.len() == 1 {
        out.push_str("1 task\n");
    } else {
        out.push_str(&format!("{} tasks\n", tasks.len()));
    }
    out
}

pub fn render_task_table(tasks: &[Task], columns: &[ReportColumn]) -> String {
    let config = ConfigMap::new();
    render_report(
        tasks,
        columns,
        &RenderContext {
            report_name: "list",
            config: &config,
            sort: None,
            id_by_uuid: None,
        },
    )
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
        assert!(out.contains("ID  Description"), "{out}");
        assert!(out.contains(" 1  Write CLI"), "{out}");
        assert!(out.ends_with("1 task\n"), "{out}");
    }

    #[test]
    fn renders_empty_table() {
        assert_eq!(render_task_table(&[], &[]), "No matches.\n");
    }

    #[test]
    fn formats_vague_durations_like_taskwarrior() {
        assert_eq!(format_vague(0), "-");
        assert_eq!(format_vague(30), "30s");
        assert_eq!(format_vague(90), "1min");
        assert_eq!(format_vague(125), "2min");
        assert_eq!(format_vague(7200), "2h");
        assert_eq!(format_vague(90000), "1d");
        assert_eq!(format_vague(14 * 86400), "2w");
        assert_eq!(format_vague(365 * 86400), "1.0y");
        assert_eq!(format_vague(438 * 86400), "1.2y");
    }

    #[test]
    fn renders_column_modifiers() {
        let mut config = ConfigMap::new();
        config.insert("tag.indicator".into(), "+".into());
        config.insert("dependency.indicator".into(), "D".into());
        let mut t = task();
        t.tags = vec!["b".into(), "a".into()];
        t.depends = vec!["11111111-1111-4111-8111-111111111111".into()];
        t.annotations.push(taskpacifist_api::Annotation {
            entry: "2026-12-18T00:00:00Z".into(),
            description: "note".into(),
        });
        let mut other = task();
        other.uuid = "11111111-1111-4111-8111-111111111111".into();
        other.id = 2;
        let id_map =
            std::collections::HashMap::from([(t.uuid.clone(), 1), (other.uuid.clone(), 2)]);
        let now = Utc::now();
        assert_eq!(
            column_value_with(&t, "tags", &config, "list", &id_map, now),
            "a b"
        );
        assert_eq!(
            column_value_with(&t, "tags.count", &config, "list", &id_map, now),
            "[2]"
        );
        assert_eq!(
            column_value_with(&t, "tags.indicator", &config, "list", &id_map, now),
            "+"
        );
        assert_eq!(
            column_value_with(&t, "depends", &config, "list", &id_map, now),
            "2"
        );
        assert_eq!(
            column_value_with(&t, "depends.indicator", &config, "list", &id_map, now),
            "D"
        );
        assert_eq!(
            column_value_with(&t, "description.count", &config, "list", &id_map, now),
            "Write CLI [1]"
        );
        assert_eq!(
            column_value_with(&t, "status.short", &config, "list", &id_map, now),
            "P"
        );
        assert_eq!(
            column_value_with(&t, "uuid.short", &config, "list", &id_map, now),
            "8a3a6a2c"
        );
    }
}
