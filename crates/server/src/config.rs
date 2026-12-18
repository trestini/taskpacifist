use std::collections::BTreeMap;

use taskpacifist_api::{Filter, ReportColumn, ReportInfo};
use taskpacifist_core::UrgencyConfig;
use turso::{Connection, Value};

use crate::error::ApiError;

pub fn default_config() -> BTreeMap<String, String> {
    let mut values = BTreeMap::new();
    let defaults: &[(&str, &str)] = &[
        ("timezone", ""),
        ("defaultwidth", "80"),
        ("defaultheight", "24"),
        ("search.case.sensitive", "1"),
        ("recurrence", "1"),
        ("hooks", "1"),
        ("nag", "You have more urgent tasks."),
        ("recurrence.limit", "1"),
        ("recurrence.confirmation", "prompt"),
        ("gc", "1"),
        ("color", "on"),
        ("_forcecolor", "off"),
        ("fontunderline", "1"),
        ("indent.annotation", "2"),
        ("indent.report", "0"),
        ("column.padding", "1"),
        ("hyphenate", "1"),
        ("print.empty.columns", "0"),
        ("displayweeknumber", "1"),
        ("weekstart", "sunday"),
        ("dateformat", "Y-M-D"),
        ("dateformat.report", ""),
        ("dateformat.info", "Y-M-D H:N:S"),
        ("dateformat.annotation", ""),
        ("active.indicator", "*"),
        ("dependency.indicator", "D"),
        ("tag.indicator", "+"),
        ("default.command", "next"),
        ("burndown.cumulative", "1"),
        ("calendar.details", "sparse"),
        ("calendar.details.report", "list"),
        ("calendar.holidays", "none"),
        ("calendar.legend", "1"),
        ("calendar.offset", "0"),
        ("calendar.offset.value", "-1"),
        ("alias.rm", "delete"),
        ("alias.history", "history.monthly"),
        ("alias.ghistory", "ghistory.monthly"),
        ("alias.burndown", "burndown.weekly"),
        ("uda.priority.type", "string"),
        ("uda.priority.label", "Priority"),
        ("uda.priority.values", "H,M,L,"),
        ("rule.color.merge", "1"),
        (
            "rule.precedence.color",
            "deleted,completed,active,keyword.,tag.,project.,overdue,scheduled,due.today,due,blocked,blocking,recurring,tagged,uda.",
        ),
        ("color.active", "rgb555 on rgb410"),
        ("color.alternate", "on gray2"),
        ("color.blocked", "white on color8"),
        ("color.blocking", "black on color15"),
        ("color.burndown.done", "on rgb010"),
        ("color.burndown.pending", "on color9"),
        ("color.burndown.started", "on color11"),
        ("color.calendar.due", "color0 on color1"),
        ("color.calendar.due.today", "color15 on color1"),
        ("color.calendar.holiday", "color0 on color11"),
        ("color.calendar.overdue", "color0 on color9"),
        ("color.calendar.scheduled", "rgb013 on color15"),
        ("color.calendar.today", "color15 on rgb013"),
        ("color.calendar.weekend", "on color235"),
        ("color.calendar.weeknumber", "rgb013"),
        ("color.completed", ""),
        ("color.debug", "color4"),
        ("color.deleted", ""),
        ("color.due", "color1"),
        ("color.due.today", "rgb400"),
        ("color.error", "white on red"),
        ("color.footnote", "color3"),
        ("color.header", "color3"),
        ("color.history.add", "color0 on rgb500"),
        ("color.history.delete", "color0 on rgb550"),
        ("color.history.done", "color0 on rgb050"),
        ("color.label", ""),
        ("color.label.sort", ""),
        ("color.overdue", "color9"),
        ("color.project.none", ""),
        ("color.recurring", "rgb013"),
        ("color.scheduled", "on rgb001"),
        ("color.summary.background", "white on color0"),
        ("color.summary.bar", "black on rgb141"),
        ("color.sync.added", "rgb010"),
        ("color.sync.changed", "color11"),
        ("color.sync.rejected", "color9"),
        ("color.tag.next", "rgb440"),
        ("color.tag.none", ""),
        ("color.tagged", "rgb031"),
        ("color.uda.priority.H", "color255"),
        ("color.uda.priority.L", "color245"),
        ("color.uda.priority.M", "color250"),
        ("color.undo.after", "color2"),
        ("color.undo.before", "color1"),
        ("color.until", ""),
        ("color.warning", "bold red"),
        ("report.list.description", "Most details of tasks"),
        ("report.list.filter", "+PENDING -WAITING"),
        ("report.list.sort", "start-,due+,project+,urgency-"),
        (
            "report.list.columns",
            "id,start.age,entry.age,depends.indicator,priority,project,tags,recur.indicator,scheduled.countdown,due,until.remaining,description.count,urgency",
        ),
        (
            "report.list.labels",
            "ID,Active,Age,D,P,Project,Tags,R,Sch,Due,Until,Description,Urg",
        ),
        ("report.long.description", "All details of tasks"),
        ("report.long.filter", "+PENDING -WAITING"),
        ("report.long.sort", "modified-"),
        (
            "report.long.columns",
            "id,start.active,entry,modified.age,depends,priority,project,tags,recur,wait.remaining,scheduled,due,until,description",
        ),
        (
            "report.long.labels",
            "ID,A,Created,Mod,Deps,P,Project,Tags,Recur,Wait,Sched,Due,Until,Description",
        ),
        ("report.ls.description", "Few details of tasks"),
        ("report.ls.filter", "+PENDING -WAITING"),
        ("report.ls.sort", "start-,description+"),
        (
            "report.ls.columns",
            "id,start.active,depends.indicator,project,tags,recur.indicator,wait.remaining,scheduled.countdown,due.countdown,until.countdown,description.count",
        ),
        (
            "report.ls.labels",
            "ID,A,D,Project,Tags,R,Wait,S,Due,Until,Description",
        ),
        ("report.minimal.description", "Minimal details of tasks"),
        ("report.minimal.filter", "+PENDING -WAITING"),
        ("report.minimal.sort", "project+/,description+"),
        (
            "report.minimal.columns",
            "id,project,tags.count,description.count",
        ),
        ("report.minimal.labels", "ID,Project,Tags,Description"),
        ("report.next.description", "Most urgent tasks"),
        ("report.next.filter", "+PENDING -WAITING limit:page"),
        ("report.next.sort", "urgency-"),
        (
            "report.next.columns",
            "id,start.age,entry.age,depends,priority,project,tags,recur,scheduled.countdown,due.relative,until.remaining,description,urgency",
        ),
        (
            "report.next.labels",
            "ID,Active,Age,Deps,P,Project,Tag,Recur,S,Due,Until,Description,Urg",
        ),
        ("report.ready.description", "Most urgent actionable tasks"),
        ("report.ready.filter", "+READY"),
        ("report.ready.sort", "start-,urgency-"),
        (
            "report.ready.columns",
            "id,start.age,entry.age,depends.indicator,priority,project,tags,recur.indicator,scheduled.countdown,due.countdown,until.remaining,description,urgency",
        ),
        (
            "report.ready.labels",
            "ID,Active,Age,D,P,Project,Tags,R,S,Due,Until,Description,Urg",
        ),
        ("report.waiting.description", "Waiting (hidden) tasks"),
        ("report.waiting.filter", "+WAITING"),
        ("report.waiting.sort", "due+,wait+,entry+"),
        (
            "report.waiting.columns",
            "id,start.active,entry.age,depends.indicator,priority,project,tags,recur.indicator,wait,wait.remaining,scheduled,due,until,description",
        ),
        (
            "report.waiting.labels",
            "ID,A,Age,D,P,Project,Tags,R,Wait,Remaining,Sched,Due,Until,Description",
        ),
        ("report.active.description", "Active tasks"),
        ("report.active.filter", "+PENDING -WAITING +ACTIVE"),
        ("report.active.sort", "project+,start+"),
        (
            "report.active.columns",
            "id,start,start.age,entry.age,depends.indicator,priority,project,tags,recur,wait,scheduled.remaining,due,until,description",
        ),
        (
            "report.active.labels",
            "ID,Started,Active,Age,D,P,Project,Tags,Recur,W,Sch,Due,Until,Description",
        ),
        ("report.all.description", "All tasks"),
        ("report.all.filter", ""),
        ("report.all.sort", "entry-"),
        (
            "report.all.columns",
            "id,status.short,uuid.short,start.active,entry.age,end.age,depends.indicator,priority,project.parent,tags.count,recur.indicator,wait.remaining,scheduled.remaining,due,until.remaining,description",
        ),
        (
            "report.all.labels",
            "ID,St,UUID,A,Age,Done,D,P,Project,Tags,R,Wait,Sch,Due,Until,Description",
        ),
        ("report.completed.description", "Completed tasks"),
        ("report.completed.filter", "status:completed -WAITING"),
        ("report.completed.sort", "end+"),
        (
            "report.completed.columns",
            "id,uuid.short,entry,end,entry.age,depends,priority,project,tags,recur.indicator,due,description",
        ),
        (
            "report.completed.labels",
            "ID,UUID,Created,Completed,Age,Deps,P,Project,Tags,R,Due,Description",
        ),
        ("report.recurring.description", "Recurring Tasks"),
        (
            "report.recurring.filter",
            "(+PENDING -WAITING +CHILD) or (status:recurring -WAITING +PARENT)",
        ),
        ("report.recurring.sort", "due+,urgency-,entry+"),
        (
            "report.recurring.columns",
            "id,start.age,entry.age,depends.indicator,priority,parent.short,project,tags,recur,scheduled.countdown,due,until.remaining,description,urgency",
        ),
        (
            "report.recurring.labels",
            "ID,Active,Age,D,P,Parent,Project,Tags,Recur,Sch,Due,Until,Description,Urg",
        ),
        ("report.overdue.description", "Overdue tasks"),
        ("report.overdue.filter", "+PENDING -WAITING +OVERDUE"),
        ("report.overdue.sort", "urgency-,due+"),
        (
            "report.overdue.columns",
            "id,start.age,entry.age,depends,priority,project,tags,recur.indicator,scheduled.countdown,due,until,description,urgency",
        ),
        (
            "report.overdue.labels",
            "ID,Active,Age,Deps,P,Project,Tag,R,S,Due,Until,Description,Urg",
        ),
        ("report.oldest.description", "Oldest tasks"),
        ("report.oldest.filter", "+PENDING -WAITING"),
        ("report.oldest.sort", "entry+"),
        (
            "report.oldest.columns",
            "id,start.age,entry,entry.age,modified.age,depends.indicator,priority,project,tags,recur.indicator,wait.remaining,scheduled.countdown,due,until.age,description",
        ),
        (
            "report.oldest.labels",
            "ID,Active,Created,Age,Mod,D,P,Project,Tags,R,Wait,Sch,Due,Until,Description",
        ),
        ("report.newest.description", "Newest tasks"),
        ("report.newest.filter", "+PENDING -WAITING"),
        ("report.newest.sort", "entry-"),
        (
            "report.newest.columns",
            "id,start.age,entry,entry.age,modified.age,depends.indicator,priority,project,tags,recur.indicator,wait.remaining,scheduled.countdown,due,until.age,description",
        ),
        (
            "report.newest.labels",
            "ID,Active,Created,Age,Mod,D,P,Project,Tags,R,Wait,Sch,Due,Until,Description",
        ),
        ("report.blocked.description", "Blocked tasks"),
        ("report.blocked.filter", "+PENDING -WAITING +BLOCKED"),
        ("report.blocked.sort", "due+,priority-,start-,project+"),
        (
            "report.blocked.columns",
            "id,depends,project,priority,due,start.active,entry.age,description",
        ),
        (
            "report.blocked.labels",
            "ID,Deps,Proj,Pri,Due,Active,Age,Description",
        ),
        ("report.unblocked.description", "Unblocked tasks"),
        ("report.unblocked.filter", "+PENDING -WAITING -BLOCKED"),
        ("report.unblocked.sort", "due+,priority-,start-,project+"),
        (
            "report.unblocked.columns",
            "id,depends,project,priority,due,start.active,entry.age,description",
        ),
        (
            "report.unblocked.labels",
            "ID,Deps,Proj,Pri,Due,Active,Age,Description",
        ),
        ("report.blocking.description", "Blocking tasks"),
        ("report.blocking.filter", "+PENDING -WAITING +BLOCKING"),
        ("report.blocking.sort", "urgency-,due+,entry+"),
        (
            "report.blocking.columns",
            "id,uuid.short,start.active,depends,project,tags,recur,wait,scheduled.remaining,due.relative,until.remaining,description.count,urgency",
        ),
        (
            "report.blocking.labels",
            "ID,UUID,A,Deps,Project,Tags,R,W,Sch,Due,Until,Description,Urg",
        ),
        (
            "report.timesheet.filter",
            "(+PENDING -WAITING start.after:now-4wks) or (+COMPLETED -WAITING end.after:now-4wks)",
        ),
    ];
    for (k, v) in defaults {
        values.insert((*k).to_string(), (*v).to_string());
    }
    values
}

pub async fn load_overrides(
    conn: &Connection,
    profile: &str,
) -> Result<BTreeMap<String, String>, ApiError> {
    let mut rows = conn
        .query(
            "SELECT key, value FROM config WHERE profile = ?1 ORDER BY key",
            [profile],
        )
        .await?;
    let mut out = BTreeMap::new();
    while let Some(row) = rows.next().await? {
        let key = value_text(row.get_value(0)?)?;
        let value = value_text(row.get_value(1)?)?;
        out.insert(key, value);
    }
    Ok(out)
}

fn value_text(value: Value) -> Result<String, ApiError> {
    match value {
        Value::Text(s) => Ok(s),
        Value::Null => Ok(String::new()),
        other => Err(ApiError::internal(format!(
            "unexpected database value type: {other:?}"
        ))),
    }
}

pub struct ConfigSnapshot {
    pub values: BTreeMap<String, String>,
    pub revision: i64,
    pub updated_at: Option<String>,
}

pub async fn load_effective_config(
    conn: &Connection,
    profile: &str,
) -> Result<ConfigSnapshot, ApiError> {
    let mut values = default_config();
    let overrides = load_overrides(conn, profile).await?;
    values.extend(overrides);

    let revision;
    let updated_at;
    {
        let mut rows = conn
            .query(
                "SELECT config_revision, config_updated_at FROM profiles WHERE profile = ?1",
                [profile],
            )
            .await?;
        if let Some(row) = rows.next().await? {
            revision = match row.get_value(0)? {
                Value::Integer(n) => n,
                _ => 0,
            };
            updated_at = match row.get_value(1)? {
                Value::Text(s) => Some(s),
                _ => None,
            };
        } else {
            revision = 0;
            updated_at = None;
        }
    }
    Ok(ConfigSnapshot {
        values,
        revision,
        updated_at,
    })
}

pub fn urgency_config(values: &BTreeMap<String, String>) -> UrgencyConfig {
    let mut config = UrgencyConfig::default();
    for (key, value) in values {
        if key.starts_with("urgency.") {
            config.apply_config(key, value);
        }
    }
    config
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecurrenceConfirmation {
    Prompt,
    Yes,
    No,
}

impl RecurrenceConfirmation {
    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" | "y" => Self::Yes,
            "0" | "false" | "no" | "off" | "n" => Self::No,
            _ => Self::Prompt,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct RecurrenceSettings {
    pub enabled: bool,
    pub gc: bool,
    pub limit: i64,
    pub confirmation: RecurrenceConfirmation,
}

pub fn search_case_sensitive(values: &BTreeMap<String, String>) -> bool {
    values
        .get("search.case.sensitive")
        .or_else(|| values.get("search.caseSensitive"))
        .map(|v| parse_config_bool(v))
        .unwrap_or(true)
}

pub fn parse_config_bool(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on" | "y"
    )
}

pub fn recurrence_settings(values: &BTreeMap<String, String>) -> RecurrenceSettings {
    let get = |key: &str| values.get(key).map(String::as_str);
    let enabled = get("recurrence").map(parse_config_bool).unwrap_or(true);
    let gc = get("gc").map(parse_config_bool).unwrap_or(true);
    let limit = get("recurrence.limit")
        .and_then(|v| v.trim().parse::<i64>().ok())
        .unwrap_or(1);
    let confirmation = get("recurrence.confirmation")
        .map(RecurrenceConfirmation::parse)
        .unwrap_or(RecurrenceConfirmation::Prompt);
    RecurrenceSettings {
        enabled,
        gc,
        limit,
        confirmation,
    }
}

pub fn parse_rc_overrides(pairs: &[(String, String)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .filter(|(k, _)| k == "rc")
        .filter_map(|(_, v)| {
            let (key, value) = v.split_once('=')?;
            if key.trim().is_empty() {
                None
            } else {
                Some((key.trim().to_string(), value.to_string()))
            }
        })
        .collect()
}

pub fn apply_overrides(values: &mut BTreeMap<String, String>, overrides: &[(String, String)]) {
    for (k, v) in overrides {
        values.insert(k.clone(), v.clone());
    }
}

pub async fn patch_config(
    conn: &Connection,
    profile: &str,
    set: &BTreeMap<String, String>,
    unset: &[String],
    now: &str,
) -> Result<(), ApiError> {
    conn.execute("BEGIN", ()).await?;
    let result: Result<(), ApiError> = async {
        conn.execute(
            "INSERT INTO profiles (profile, next_task_id, config_revision) VALUES (?1, 1, 0) ON CONFLICT(profile) DO NOTHING",
            [profile],
        )
        .await?;
        for (key, value) in set {
            if key.trim().is_empty() {
                return Err(ApiError::validation_field(
                    "set",
                    "invalid_config_key",
                    "config key must not be empty",
                ));
            }
            conn.execute(
                "DELETE FROM config WHERE profile = ?1 AND key = ?2",
                [profile, key.as_str()],
            )
            .await?;
            conn.execute(
                "INSERT INTO config (profile, key, value) VALUES (?1, ?2, ?3)",
                [profile, key.as_str(), value.as_str()],
            )
            .await?;
        }
        for key in unset {
            conn.execute(
                "DELETE FROM config WHERE profile = ?1 AND key = ?2",
                [profile, key.as_str()],
            )
            .await?;
        }
        conn.execute(
            "UPDATE profiles SET config_revision = config_revision + 1, config_updated_at = ?2 WHERE profile = ?1",
            [profile, now],
        )
        .await?;
        Ok(())
    }
    .await;

    match result {
        Ok(()) => {
            conn.execute("COMMIT", ()).await?;
            Ok(())
        }
        Err(err) => {
            let _ = conn.execute("ROLLBACK", ()).await;
            Err(err)
        }
    }
}

#[derive(Debug, Clone)]
pub struct ReportDef {
    pub name: String,
    pub description: Option<String>,
    pub columns: Vec<String>,
    pub labels: Vec<String>,
    pub sort: Option<String>,
    pub filter: Option<String>,
}

fn split_csv(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

pub fn report_names(values: &BTreeMap<String, String>) -> Vec<String> {
    let mut names: Vec<String> = values
        .keys()
        .filter_map(|k| {
            let rest = k.strip_prefix("report.")?;
            let (name, attr) = rest.rsplit_once('.')?;
            if matches!(
                attr,
                "columns" | "filter" | "sort" | "labels" | "description"
            ) {
                Some(name.to_string())
            } else {
                None
            }
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

pub fn get_report(values: &BTreeMap<String, String>, name: &str) -> Option<ReportDef> {
    let prefix = format!("report.{name}.");
    let get = |attr: &str| values.get(&format!("{prefix}{attr}")).cloned();
    let columns = get("columns").map(|c| split_csv(&c)).unwrap_or_default();
    let filter = get("filter");
    if columns.is_empty() {
        return None;
    }
    let labels = get("labels").map(|l| split_csv(&l)).unwrap_or_default();
    let description = get("description").filter(|s| !s.is_empty());
    let sort = get("sort").filter(|s| !s.is_empty());
    Some(ReportDef {
        name: name.to_string(),
        description,
        columns,
        labels,
        sort,
        filter: filter.filter(|s| !s.trim().is_empty()),
    })
}

pub fn report_to_api(def: &ReportDef) -> ReportInfo {
    let columns = def
        .columns
        .iter()
        .enumerate()
        .map(|(i, name)| ReportColumn {
            name: name.clone(),
            label: def.labels.get(i).cloned(),
            format: None,
            width: None,
        })
        .collect();
    ReportInfo {
        name: def.name.clone(),
        description: def.description.clone(),
        columns,
        sort: def.sort.clone(),
        filter: def.filter.as_ref().map(|f| Filter::Raw(f.clone())),
    }
}
