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
        ("search.caseSensitive", "off"),
        ("recurrence", "1"),
        ("recurrence.limit", "1"),
        ("recurrence.confirmation", "prompt"),
        ("gc", "1"),
        ("report.list.description", "Most recent tasks."),
        ("report.list.filter", "status:pending"),
        ("report.list.sort", "start-,due+,project+"),
        ("report.list.columns", "id,project,priority,due,description"),
        ("report.list.labels", "ID,Project,Pri,Due,Description"),
        ("report.next.description", "Most urgent tasks."),
        ("report.next.filter", "status:pending -WAITING"),
        ("report.next.sort", "urgency-"),
        (
            "report.next.columns",
            "id,project,priority,due,urgency,description",
        ),
        ("report.next.labels", "ID,Project,Pri,Due,Urg,Description"),
        ("report.ready.description", "Most urgent actionable tasks."),
        ("report.ready.filter", "status:pending -WAITING +READY"),
        ("report.ready.sort", "urgency-"),
        (
            "report.ready.columns",
            "id,project,priority,due,urgency,description",
        ),
        ("report.ready.labels", "ID,Project,Pri,Due,Urg,Description"),
        (
            "report.waiting.description",
            "Tasks waiting for a later date.",
        ),
        ("report.waiting.filter", "status:waiting"),
        ("report.waiting.sort", "wait+"),
        (
            "report.waiting.columns",
            "id,project,priority,wait,due,description",
        ),
        (
            "report.waiting.labels",
            "ID,Project,Pri,Wait,Due,Description",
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

#[derive(Debug, Clone, Copy)]
pub struct RecurrenceSettings {
    pub enabled: bool,
    pub gc: bool,
    pub limit: i64,
    pub confirmation: bool,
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
        .map(parse_config_bool)
        .unwrap_or(false);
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
    if columns.is_empty() && filter.is_none() {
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
