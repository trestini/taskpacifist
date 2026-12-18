use chrono::{DateTime, Duration, Utc};
use uuid::Uuid;

use crate::date::{TimeContext, format_utc, parse_datetime};
use crate::model::{Task, TaskStatus};

/// Parses a Taskwarrior recurrence period such as `daily`, `2w`, `3mo` or
/// `P1M` into a fixed duration. Calendar months are approximated by 30 days
/// and years by 365 days.
pub fn parse_recur_period(spec: &str) -> Option<Duration> {
    let s = spec.trim().to_ascii_lowercase();
    if s.is_empty() {
        return None;
    }
    let named = match s.as_str() {
        "daily" | "day" | "days" => Some(Duration::days(1)),
        "weekly" | "week" | "weeks" => Some(Duration::days(7)),
        "biweekly" | "fortnightly" => Some(Duration::days(14)),
        "monthly" | "month" | "months" => Some(Duration::days(30)),
        "quarterly" => Some(Duration::days(91)),
        "semiannual" | "semiannually" => Some(Duration::days(182)),
        "yearly" | "annual" | "year" | "years" => Some(Duration::days(365)),
        _ => None,
    };
    if named.is_some() {
        return named;
    }
    let split = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let digits = &s[..split];
    let unit = &s[split..];
    let count: i64 = if digits.is_empty() {
        1
    } else {
        digits.parse().ok()?
    };
    if count <= 0 {
        return None;
    }
    match unit {
        "s" | "sec" | "secs" | "second" | "seconds" => Some(Duration::seconds(count)),
        "min" | "mins" | "minute" | "minutes" => Some(Duration::minutes(count)),
        "h" | "hr" | "hrs" | "hour" | "hours" => Some(Duration::hours(count)),
        "d" | "day" | "days" => Some(Duration::days(count)),
        "w" | "wk" | "wks" | "week" | "weeks" => Some(Duration::weeks(count)),
        "m" | "mo" | "mon" | "month" | "months" => Some(Duration::days(count * 30)),
        "q" | "quarter" | "quarters" => Some(Duration::days(count * 91)),
        "y" | "yr" | "yrs" | "year" | "years" => Some(Duration::days(count * 365)),
        _ => None,
    }
}

fn base_date(task: &Task, ctx: &TimeContext) -> DateTime<Utc> {
    if task.rtype.as_deref() == Some("chained") {
        return ctx.now;
    }
    for candidate in [
        task.due.as_deref(),
        task.scheduled.as_deref(),
        task.wait.as_deref(),
    ] {
        if let Some(raw) = candidate {
            if let Ok(dt) = parse_datetime(raw, ctx) {
                return dt;
            }
        }
    }
    ctx.now
}

fn until_date(task: &Task, ctx: &TimeContext) -> Option<DateTime<Utc>> {
    task.until
        .as_deref()
        .and_then(|raw| parse_datetime(raw, ctx).ok())
}

/// Computes the next due instant for a recurring task, advancing until it is
/// in the future. Returns `None` when recurrence is invalid or the series has
/// passed its `until` bound.
pub fn next_recurrence_due(task: &Task, ctx: &TimeContext) -> Option<DateTime<Utc>> {
    let period = parse_recur_period(task.recur.as_deref()?)?;
    if period <= Duration::zero() {
        return None;
    }
    let mut next = base_date(task, ctx) + period;
    let mut guard = 0;
    while next <= ctx.now && guard < 10_000 {
        next += period;
        guard += 1;
    }
    if let Some(limit) = until_date(task, ctx) {
        if next > limit {
            return None;
        }
    }
    Some(next)
}

/// Builds the next instance of a recurring task after `task` has been
/// completed. The new instance receives `new_id`, a fresh UUID and points at
/// the completed task through `parent`.
pub fn spawn_recurrence(task: &Task, ctx: &TimeContext, new_id: i64) -> Option<Task> {
    let next_due = next_recurrence_due(task, ctx)?;
    let now = format_utc(ctx.now);
    Some(Task {
        uuid: Uuid::new_v4(),
        id: new_id,
        description: task.description.clone(),
        status: TaskStatus::Pending,
        project: task.project.clone(),
        priority: task.priority.clone(),
        due: Some(format_utc(next_due)),
        scheduled: task.scheduled.clone(),
        wait: None,
        until: task.until.clone(),
        entry: now.clone(),
        modified: now,
        start: None,
        end: None,
        recur: task.recur.clone(),
        rtype: task.rtype.clone(),
        mask: None,
        parent: Some(task.uuid),
        tags: task.tags.clone(),
        annotations: Vec::new(),
        depends: task.depends.clone(),
        udas: task.udas.clone(),
        revision: 1,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use chrono_tz::UTC;

    fn task(due: &str) -> Task {
        Task {
            uuid: Uuid::new_v4(),
            id: 1,
            description: "water plants".into(),
            status: TaskStatus::Pending,
            project: None,
            priority: None,
            due: Some(due.into()),
            scheduled: None,
            wait: None,
            until: None,
            entry: "2026-01-01T00:00:00Z".into(),
            modified: "2026-01-01T00:00:00Z".into(),
            start: None,
            end: None,
            recur: Some("daily".into()),
            rtype: Some("periodic".into()),
            mask: None,
            parent: None,
            tags: vec!["home".into()],
            annotations: Vec::new(),
            depends: Vec::new(),
            udas: Default::default(),
            revision: 1,
        }
    }

    #[test]
    fn next_daily_instance_is_in_the_future() {
        let ctx = TimeContext::new(Utc.with_ymd_and_hms(2026, 1, 10, 12, 0, 0).unwrap(), UTC);
        let t = task("2026-01-09T09:00:00Z");
        let next = spawn_recurrence(&t, &ctx, 7).unwrap();
        assert_eq!(next.id, 7);
        assert_eq!(next.parent, Some(t.uuid));
        assert_eq!(next.due.as_deref(), Some("2026-01-11T09:00:00Z"));
        assert_eq!(next.tags, vec!["home".to_string()]);
        assert!(next.annotations.is_empty());
    }

    #[test]
    fn until_bound_stops_series() {
        let ctx = TimeContext::new(Utc.with_ymd_and_hms(2026, 1, 10, 12, 0, 0).unwrap(), UTC);
        let mut t = task("2026-01-11T09:00:00Z");
        t.until = Some("2026-01-11T10:00:00Z".into());
        assert!(spawn_recurrence(&t, &ctx, 2).is_none());
    }

    #[test]
    fn parses_recurrence_periods() {
        assert_eq!(parse_recur_period("2w"), Some(Duration::weeks(2)));
        assert_eq!(parse_recur_period("monthly"), Some(Duration::days(30)));
        assert_eq!(parse_recur_period("3mo"), Some(Duration::days(90)));
        assert_eq!(parse_recur_period("nonsense"), None);
    }
}
