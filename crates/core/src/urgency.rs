use chrono::{DateTime, Utc};

use crate::date::{TimeContext, parse_datetime};
use crate::model::{Task, TaskStatus};

#[derive(Debug, Clone, PartialEq)]
enum UserRule {
    UdaPresent {
        name: String,
        coefficient: f64,
    },
    UdaValue {
        name: String,
        value: String,
        coefficient: f64,
    },
    Project {
        project: String,
        coefficient: f64,
    },
    Tag {
        tag: String,
        coefficient: f64,
    },
    Keyword {
        keyword: String,
        coefficient: f64,
    },
}

impl UserRule {
    fn same_target(&self, other: &Self) -> bool {
        match (self, other) {
            (UserRule::UdaPresent { name: a, .. }, UserRule::UdaPresent { name: b, .. }) => a == b,
            (
                UserRule::UdaValue {
                    name: n1,
                    value: v1,
                    ..
                },
                UserRule::UdaValue {
                    name: n2,
                    value: v2,
                    ..
                },
            ) => n1 == n2 && v1 == v2,
            (UserRule::Project { project: a, .. }, UserRule::Project { project: b, .. }) => a == b,
            (UserRule::Tag { tag: a, .. }, UserRule::Tag { tag: b, .. }) => a == b,
            (UserRule::Keyword { keyword: a, .. }, UserRule::Keyword { keyword: b, .. }) => a == b,
            _ => false,
        }
    }

    fn coefficient(&self) -> f64 {
        match self {
            UserRule::UdaPresent { coefficient, .. }
            | UserRule::UdaValue { coefficient, .. }
            | UserRule::Project { coefficient, .. }
            | UserRule::Tag { coefficient, .. }
            | UserRule::Keyword { coefficient, .. } => *coefficient,
        }
    }
}

#[derive(Debug, Clone)]
pub struct UrgencyConfig {
    pub project: f64,
    pub active: f64,
    pub scheduled: f64,
    pub waiting: f64,
    pub blocked: f64,
    pub annotations: f64,
    pub tags: f64,
    pub due: f64,
    pub blocking: f64,
    pub age: f64,
    pub age_max: f64,
    pub inherit: bool,
    rules: Vec<UserRule>,
}

impl Default for UrgencyConfig {
    fn default() -> Self {
        Self {
            project: 1.0,
            active: 4.0,
            scheduled: 5.0,
            waiting: -3.0,
            blocked: -5.0,
            annotations: 1.0,
            tags: 1.0,
            due: 12.0,
            blocking: 8.0,
            age: 2.0,
            age_max: 365.0,
            inherit: false,
            rules: vec![
                UserRule::UdaValue {
                    name: "priority".into(),
                    value: "H".into(),
                    coefficient: 6.0,
                },
                UserRule::UdaValue {
                    name: "priority".into(),
                    value: "M".into(),
                    coefficient: 3.9,
                },
                UserRule::UdaValue {
                    name: "priority".into(),
                    value: "L".into(),
                    coefficient: 1.8,
                },
                UserRule::Tag {
                    tag: "next".into(),
                    coefficient: 15.0,
                },
            ],
        }
    }
}

impl UrgencyConfig {
    pub fn apply_config(&mut self, key: &str, raw_value: &str) {
        let value = raw_value.trim();
        let number = || value.parse::<f64>().ok();
        match key {
            "urgency.project.coefficient" => {
                if let Some(v) = number() {
                    self.project = v;
                }
            }
            "urgency.active.coefficient" => {
                if let Some(v) = number() {
                    self.active = v;
                }
            }
            "urgency.scheduled.coefficient" => {
                if let Some(v) = number() {
                    self.scheduled = v;
                }
            }
            "urgency.waiting.coefficient" => {
                if let Some(v) = number() {
                    self.waiting = v;
                }
            }
            "urgency.blocked.coefficient" => {
                if let Some(v) = number() {
                    self.blocked = v;
                }
            }
            "urgency.annotations.coefficient" => {
                if let Some(v) = number() {
                    self.annotations = v;
                }
            }
            "urgency.tags.coefficient" => {
                if let Some(v) = number() {
                    self.tags = v;
                }
            }
            "urgency.due.coefficient" => {
                if let Some(v) = number() {
                    self.due = v;
                }
            }
            "urgency.blocking.coefficient" => {
                if let Some(v) = number() {
                    self.blocking = v;
                }
            }
            "urgency.age.coefficient" => {
                if let Some(v) = number() {
                    self.age = v;
                }
            }
            "urgency.age.max" => {
                if let Some(v) = number() {
                    self.age_max = v;
                }
            }
            "urgency.inherit" => {
                self.inherit = parse_bool(value);
            }
            _ => {
                if let Some(rest) = key.strip_prefix("urgency.user.") {
                    let Some(inner) = rest.strip_suffix(".coefficient") else {
                        return;
                    };
                    let Some(v) = number() else { return };
                    let rule = if let Some(project) = inner.strip_prefix("project.") {
                        UserRule::Project {
                            project: project.to_string(),
                            coefficient: v,
                        }
                    } else if let Some(tag) = inner.strip_prefix("tag.") {
                        UserRule::Tag {
                            tag: tag.to_string(),
                            coefficient: v,
                        }
                    } else if let Some(keyword) = inner.strip_prefix("keyword.") {
                        UserRule::Keyword {
                            keyword: keyword.to_string(),
                            coefficient: v,
                        }
                    } else {
                        return;
                    };
                    self.set_rule(rule);
                } else if let Some(rest) = key.strip_prefix("urgency.uda.") {
                    let Some(inner) = rest.strip_suffix(".coefficient") else {
                        return;
                    };
                    let Some(v) = number() else { return };
                    if inner.is_empty() {
                        return;
                    }
                    let rule = if let Some((name, value)) = inner.split_once('.') {
                        UserRule::UdaValue {
                            name: name.to_string(),
                            value: value.to_string(),
                            coefficient: v,
                        }
                    } else {
                        UserRule::UdaPresent {
                            name: inner.to_string(),
                            coefficient: v,
                        }
                    };
                    self.set_rule(rule);
                }
            }
        }
    }

    fn set_rule(&mut self, rule: UserRule) {
        if let Some(existing) = self.rules.iter_mut().find(|r| r.same_target(&rule)) {
            *existing = rule;
        } else {
            self.rules.push(rule);
        }
    }
}

fn parse_bool(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on" | "y"
    )
}

fn urgency_count_factor(count: usize) -> f64 {
    match count {
        0 => 0.0,
        1 => 0.8,
        2 => 0.9,
        _ => 1.0,
    }
}

fn weighted(value: f64, coefficient: f64) -> f64 {
    if coefficient.abs() > f64::EPSILON {
        value * coefficient
    } else {
        0.0
    }
}

fn uda_present(task: &Task, name: &str) -> bool {
    if name == "priority" {
        task.priority.is_some()
    } else {
        task.udas.contains_key(name)
    }
}

fn uda_value(task: &Task, name: &str) -> Option<String> {
    if name == "priority" {
        task.priority.clone()
    } else {
        task.get_uda_string(name)
    }
}

pub fn calculate_urgency(
    task: &Task,
    is_blocked: bool,
    is_blocking: bool,
    due: Option<DateTime<Utc>>,
    scheduled: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    config: &UrgencyConfig,
) -> f64 {
    let mut value = 0.0;
    value += weighted(
        if task.project.is_some() { 1.0 } else { 0.0 },
        config.project,
    );
    value += weighted(if task.start.is_some() { 1.0 } else { 0.0 }, config.active);
    value += weighted(
        if scheduled.map(|s| s < now).unwrap_or(false) {
            1.0
        } else {
            0.0
        },
        config.scheduled,
    );
    let waiting = task.status == TaskStatus::Waiting
        || (task.status == TaskStatus::Pending
            && task
                .wait
                .as_deref()
                .and_then(|raw| DateTime::parse_from_rfc3339(raw).ok())
                .map(|dt| dt.with_timezone(&Utc) > now)
                .unwrap_or(false));
    value += weighted(if waiting { 1.0 } else { 0.0 }, config.waiting);
    value += weighted(if is_blocked { 1.0 } else { 0.0 }, config.blocked);
    value += weighted(
        urgency_count_factor(task.annotations.len()),
        config.annotations,
    );
    value += weighted(urgency_count_factor(task.tags.len()), config.tags);
    if let Some(due) = due {
        let days_overdue = (now - due).num_seconds() as f64 / 86_400.0;
        let factor = if days_overdue >= 7.0 {
            1.0
        } else if days_overdue >= -14.0 {
            ((days_overdue + 14.0) * 0.8 / 21.0) + 0.2
        } else {
            0.2
        };
        value += weighted(factor, config.due);
    }
    value += weighted(if is_blocking { 1.0 } else { 0.0 }, config.blocking);

    let entry = task
        .entry
        .parse::<DateTime<Utc>>()
        .ok()
        .or_else(|| parse_datetime(&task.entry, &TimeContext::new(now, chrono_tz::UTC)).ok());
    let age_factor = if let Some(entry) = entry {
        let age_days = ((now - entry).num_seconds() / 86_400) as f64;
        if config.age_max == 0.0 || age_days > config.age_max {
            1.0
        } else {
            age_days / config.age_max
        }
    } else {
        1.0
    };
    value += weighted(age_factor, config.age);

    for rule in &config.rules {
        let coefficient = rule.coefficient();
        if coefficient.abs() <= f64::EPSILON {
            continue;
        }
        let matched = match rule {
            UserRule::UdaPresent { name, .. } => uda_present(task, name),
            UserRule::UdaValue { name, value, .. } => {
                uda_value(task, name).as_deref() == Some(value.as_str())
            }
            UserRule::Project { project, .. } => task
                .project
                .as_deref()
                .map(|p| p == project || p.starts_with(&format!("{project}.")))
                .unwrap_or(false),
            UserRule::Tag { tag, .. } => task.has_tag(tag),
            UserRule::Keyword { keyword, .. } => task.description.contains(keyword),
        };
        if matched {
            value += coefficient;
        }
    }

    (value * 100_000.0).round() / 100_000.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn sample_task() -> Task {
        Task {
            uuid: uuid::Uuid::nil(),
            id: 1,
            description: "alpha sample".into(),
            status: TaskStatus::Pending,
            project: Some("foo.bar".into()),
            priority: Some("H".into()),
            due: None,
            scheduled: None,
            wait: None,
            until: None,
            entry: "2026-01-01T00:00:00Z".into(),
            modified: "2026-01-01T00:00:00Z".into(),
            start: None,
            end: None,
            recur: None,
            rtype: None,
            mask: None,
            imask: None,
            parent: None,
            tags: vec!["next".into(), "mytag".into()],
            annotations: Vec::new(),
            depends: Vec::new(),
            udas: serde_json::Map::new(),
            revision: 1,
        }
    }

    #[test]
    fn applies_config_coefficients_and_user_rules() {
        let mut config = UrgencyConfig::default();
        for (key, value) in [
            ("urgency.project.coefficient", "10"),
            ("urgency.uda.priority.H.coefficient", "1"),
            ("urgency.user.tag.next.coefficient", "0"),
            ("urgency.user.tag.mytag.coefficient", "2"),
            ("urgency.user.project.foo.coefficient", "3"),
            ("urgency.user.keyword.alpha.coefficient", "4"),
            ("urgency.age.max", "0"),
            ("urgency.inherit", "on"),
        ] {
            config.apply_config(key, value);
        }
        assert_eq!(config.project, 10.0);
        assert_eq!(config.age_max, 0.0);
        assert!(config.inherit);
        let task = sample_task();
        let now = chrono::Utc.with_ymd_and_hms(2026, 1, 2, 0, 0, 0).unwrap();
        let urgency = calculate_urgency(&task, false, false, None, None, now, &config);
        // project 10 + priority H 1 + tags factor 0.9 + tag mytag 2 +
        // project prefix foo 3 + keyword alpha 4 + age capped at 1 * 2
        assert!((urgency - 22.9).abs() < 1e-5, "urgency={urgency}");
    }

    #[test]
    fn uda_present_rule_matches_builtin_priority() {
        let mut config = UrgencyConfig::default();
        config.apply_config("urgency.uda.priority.coefficient", "7");
        let task = sample_task();
        let now = chrono::Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let urgency = calculate_urgency(&task, false, false, None, None, now, &config);
        // project 1 + priority H 6 + udas presence 7 + tags 0.9 + next 15
        assert!((urgency - 29.9).abs() < 1e-5, "urgency={urgency}");
    }

    #[test]
    fn inheritance_raises_blocking_task_and_adds_tiebreak() {
        use crate::model::compute_all_with_config;
        let now = chrono::Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let mut parent = sample_task();
        parent.uuid = uuid::Uuid::from_u128(1);
        parent.description = "parent".into();
        parent.project = None;
        parent.priority = None;
        parent.tags.clear();
        parent.entry = "2026-01-01T00:00:00Z".into();
        let mut child = parent.clone();
        child.uuid = uuid::Uuid::from_u128(2);
        child.description = "child".into();
        child.priority = Some("H".into());
        child.depends = vec![parent.uuid];
        let ctx = TimeContext::new(now, chrono_tz::UTC);
        let tasks = vec![parent, child];
        let default_out = compute_all_with_config(&tasks, &ctx, &UrgencyConfig::default());
        let parent_default = default_out[&uuid::Uuid::from_u128(1)].urgency;
        let child_urgency = default_out[&uuid::Uuid::from_u128(2)].urgency;
        // blocking 8 vs blocked -5 + priority 6
        assert!((parent_default - 8.0).abs() < 1e-5);
        assert!((child_urgency - 1.0).abs() < 1e-5);

        let mut config = UrgencyConfig::default();
        config.inherit = true;
        let inherited = compute_all_with_config(&tasks, &ctx, &config);
        let parent_inherited = inherited[&uuid::Uuid::from_u128(1)].urgency;
        assert!((parent_inherited - 8.01).abs() < 1e-5);

        let mut high_child = tasks.clone();
        high_child[1].tags.push("next".into());
        let inherited = compute_all_with_config(&high_child, &ctx, &config);
        let parent_inherited = inherited[&uuid::Uuid::from_u128(1)].urgency;
        let child_inherited = inherited[&uuid::Uuid::from_u128(2)].urgency;
        assert!((parent_inherited - (child_inherited + 0.01)).abs() < 1e-5);
    }
}
