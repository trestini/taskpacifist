use chrono::{DateTime, Datelike, Duration, NaiveDate, TimeZone, Utc};
use chrono_tz::Tz;
use uuid::Uuid;

use crate::date::{TimeContext, format_utc, parse_datetime};
use crate::model::{Task, TaskStatus};

/// Parses a Taskwarrior recurrence period such as `daily`, `2w`, `3mo` or
/// `P1M` into a fixed duration. Calendar months and years are approximated by
/// 30 and 365 days here; `next_recurrence_date` performs calendar arithmetic
/// for monthly periods.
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
    if let Some(duration) = parse_iso_duration(&s) {
        return Some(duration);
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

fn parse_iso_duration(spec: &str) -> Option<Duration> {
    let rest = spec.strip_prefix('p')?;
    if rest.is_empty() {
        return None;
    }
    let (date_part, time_part) = match rest.find('t') {
        Some(idx) => (&rest[..idx], &rest[idx + 1..]),
        None => (rest, ""),
    };
    let mut seconds: i64 = 0;
    for (part, in_time) in [(date_part, false), (time_part, true)] {
        let bytes = part.as_bytes();
        let mut i = 0;
        let mut found = false;
        while i < bytes.len() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if start == i || i >= bytes.len() {
                return None;
            }
            let n: i64 = part[start..i].parse().ok()?;
            let unit = bytes[i] as char;
            i += 1;
            found = true;
            let factor = match (in_time, unit) {
                (false, 'w') | (false, 'W') => 7 * 86_400,
                (false, 'd') | (false, 'D') => 86_400,
                (false, 'y') | (false, 'Y') => 365 * 86_400,
                (false, 'm') | (false, 'M') => 30 * 86_400,
                (true, 'h') | (true, 'H') => 3_600,
                (true, 'm') | (true, 'M') => 60,
                (true, 's') | (true, 'S') => 1,
                _ => return None,
            };
            seconds = seconds.checked_add(n.checked_mul(factor)?)?;
        }
        if !part.is_empty() && !found {
            return None;
        }
    }
    Some(Duration::seconds(seconds))
}

fn add_months(current: DateTime<Utc>, months: i32, tz: Tz) -> Option<DateTime<Utc>> {
    let local = current.with_timezone(&tz);
    let naive = local.naive_local();
    let year = naive.year();
    let month = naive.month() as i32;
    let total = year
        .checked_mul(12)?
        .checked_add(month - 1)?
        .checked_add(months)?;
    let new_year = total.div_euclid(12);
    let new_month = (total.rem_euclid(12) + 1) as u32;
    let first = NaiveDate::from_ymd_opt(new_year, new_month, 1)?;
    let next_month = if new_month == 12 {
        NaiveDate::from_ymd_opt(new_year + 1, 1, 1)?
    } else {
        NaiveDate::from_ymd_opt(new_year, new_month + 1, 1)?
    };
    let last_day = (next_month - first).num_days() as u32;
    let day = naive.day().min(last_day);
    let date = NaiveDate::from_ymd_opt(new_year, new_month, day)?;
    let target = date.and_time(naive.time());
    let converted = match tz.from_local_datetime(&target) {
        chrono::LocalResult::Single(dt) => dt,
        chrono::LocalResult::Ambiguous(a, b) => a.min(b),
        chrono::LocalResult::None => {
            // DST gap: move forward one hour to find a valid local instant.
            tz.from_local_datetime(&(target + Duration::hours(1)))
                .earliest()?
        }
    };
    Some(converted.with_timezone(&Utc))
}

/// Advances a recurrence date to the next occurrence, honoring Taskwarrior's
/// calendar-aware monthly and weekday rules.
pub fn next_recurrence_date(current: DateTime<Utc>, spec: &str, tz: Tz) -> Option<DateTime<Utc>> {
    let s = spec.trim().to_ascii_lowercase();
    if s.is_empty() {
        return None;
    }
    if s == "monthly" || s == "p1m" {
        return add_months(current, 1, tz);
    }
    if s == "weekdays" {
        let dow = current.with_timezone(&tz).weekday().num_days_from_monday();
        let days = match dow {
            4 => 3,
            5 => 2,
            _ => 1,
        };
        return Some(current + Duration::days(days));
    }
    if let Some(prefix) = s.strip_suffix('m') {
        if !prefix.is_empty() && prefix.chars().all(|c| c.is_ascii_digit()) {
            let increment: i32 = prefix.parse().ok()?;
            if increment <= 0 {
                return None;
            }
            return add_months(current, increment, tz);
        }
    }
    let period = parse_recur_period(&s)?;
    if period <= Duration::zero() {
        return None;
    }
    Some(current + period)
}

fn parse_stored_date(raw: Option<&str>, ctx: &TimeContext) -> Option<DateTime<Utc>> {
    let raw = raw?;
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
        .or_else(|| parse_datetime(raw, ctx).ok())
}

/// Generates the due dates for a recurring template, mirroring Taskwarrior's
/// `generateDueDates`. Returns `None` when the template is depleted (all due
/// dates up to `until` have been generated and are no longer pending).
pub fn generate_due_dates(
    template: &Task,
    ctx: &TimeContext,
    limit: i64,
) -> Option<Vec<DateTime<Utc>>> {
    let due = parse_stored_date(template.due.as_deref(), ctx)?;
    let recur = template.recur.as_deref()?;
    let until = parse_stored_date(template.until.as_deref(), ctx);
    let mut all_due = Vec::new();
    let mut counter: i64 = 0;
    let mut i = due;
    let mut guard = 0;
    loop {
        all_due.push(i);
        if let Some(until) = until {
            if i > until {
                let mask = template.mask.as_deref().unwrap_or("");
                if mask.len() == all_due.len() && !mask.contains('-') {
                    return None;
                }
                return Some(all_due);
            }
        }
        if i > ctx.now {
            counter += 1;
        }
        if counter >= limit {
            return Some(all_due);
        }
        guard += 1;
        if guard > 100_000 {
            return Some(all_due);
        }
        match next_recurrence_date(i, recur, ctx.tz) {
            Some(next) if next > i => i = next,
            _ => return Some(all_due),
        }
    }
}

fn shift_date(
    template: &Task,
    field: Option<&str>,
    new_due: DateTime<Utc>,
    ctx: &TimeContext,
) -> Option<DateTime<Utc>> {
    let old_value = parse_stored_date(field, ctx)?;
    let old_due = parse_stored_date(template.due.as_deref(), ctx)?;
    let delta = old_value - old_due;
    Some(new_due + delta)
}

pub fn build_recurrence_child(
    template: &Task,
    due: DateTime<Utc>,
    index: usize,
    ctx: &TimeContext,
) -> Task {
    let now = format_utc(ctx.now);
    let has_wait = template.wait.is_some();
    let wait = if has_wait {
        shift_date(template, template.wait.as_deref(), due, ctx)
            .map(format_utc)
            .or_else(|| template.wait.clone())
    } else {
        None
    };
    let scheduled = if template.scheduled.is_some() {
        shift_date(template, template.scheduled.as_deref(), due, ctx)
            .map(format_utc)
            .or_else(|| template.scheduled.clone())
    } else {
        None
    };
    Task {
        uuid: Uuid::new_v4(),
        id: 0,
        description: template.description.clone(),
        status: if has_wait {
            TaskStatus::Waiting
        } else {
            TaskStatus::Pending
        },
        project: template.project.clone(),
        priority: template.priority.clone(),
        due: Some(format_utc(due)),
        scheduled,
        wait,
        until: template.until.clone(),
        entry: now.clone(),
        modified: now,
        start: None,
        end: None,
        recur: template.recur.clone(),
        rtype: template.rtype.clone(),
        mask: None,
        imask: Some(index as i64),
        parent: Some(template.uuid),
        tags: template.tags.clone(),
        annotations: template.annotations.clone(),
        depends: template.depends.clone(),
        udas: template.udas.clone(),
        revision: 1,
    }
}

fn mask_char(status: TaskStatus) -> char {
    match status {
        TaskStatus::Pending => '-',
        TaskStatus::Completed => '+',
        TaskStatus::Deleted => 'X',
        TaskStatus::Waiting => 'W',
        TaskStatus::Recurring => '?',
    }
}

/// Updates the parent template's mask to reflect a child's status. Returns
/// true if the parent mask changed.
pub fn update_recurrence_mask(child: &Task, parent: &mut Task) -> bool {
    let Some(index) = child.imask.filter(|i| *i >= 0) else {
        return false;
    };
    let index = index as usize;
    let ch = mask_char(child.status);
    let mut mask = parent.mask.clone().unwrap_or_default();
    let mut chars: Vec<char> = mask.chars().collect();
    if chars.len() <= index {
        while chars.len() < index {
            chars.push('?');
        }
        chars.push(ch);
    } else {
        chars[index] = ch;
    }
    mask = chars.into_iter().collect();
    if parent.mask.as_deref() == Some(mask.as_str()) {
        false
    } else {
        parent.mask = Some(mask);
        true
    }
}

#[derive(Debug, Default)]
pub struct RecurrenceRefresh {
    pub updated: Vec<Task>,
    pub created: Vec<Task>,
}

fn plan_chained(
    template: &Task,
    all_tasks: &[Task],
    ctx: &TimeContext,
    updated: &mut Vec<Task>,
    created: &mut Vec<Task>,
) {
    let now_string = format_utc(ctx.now);
    let mut children: Vec<&Task> = all_tasks
        .iter()
        .filter(|t| t.parent == Some(template.uuid))
        .collect();
    children.sort_by_key(|t| t.imask.unwrap_or(-1));
    let until = parse_stored_date(template.until.as_deref(), ctx);
    let mut template_update = template.clone();
    if children.is_empty() {
        let Some(due) = parse_stored_date(template.due.as_deref(), ctx) else {
            return;
        };
        if until.map(|u| due > u).unwrap_or(false) {
            template_update.status = TaskStatus::Deleted;
            template_update.end = Some(now_string.clone());
            template_update.modified = now_string;
            template_update.revision += 1;
            updated.push(template_update);
            return;
        }
        let child = build_recurrence_child(template, due, 0, ctx);
        let mut mask = template.mask.clone().unwrap_or_default();
        mask.push(mask_char(child.status));
        template_update.mask = Some(mask);
        template_update.modified = now_string;
        template_update.revision += 1;
        created.push(child);
        updated.push(template_update);
        return;
    }
    let latest = children[children.len() - 1];
    if !matches!(latest.status, TaskStatus::Completed | TaskStatus::Deleted) {
        return;
    }
    let next_index = latest.imask.unwrap_or(-1).max(-1) as usize + 1;
    let base = parse_stored_date(latest.end.as_deref(), ctx).unwrap_or(ctx.now);
    let Some(recur) = template.recur.as_deref() else {
        return;
    };
    let Some(next_due) = next_recurrence_date(base, recur, ctx.tz) else {
        return;
    };
    if until.map(|u| next_due > u).unwrap_or(false) {
        template_update.status = TaskStatus::Deleted;
        template_update.end = Some(now_string.clone());
        template_update.modified = now_string;
        template_update.revision += 1;
        updated.push(template_update);
        return;
    }
    let child = build_recurrence_child(template, next_due, next_index, ctx);
    let mut mask: Vec<char> = template_update
        .mask
        .clone()
        .unwrap_or_default()
        .chars()
        .collect();
    while mask.len() < next_index {
        mask.push('?');
    }
    mask.push(mask_char(child.status));
    template_update.mask = Some(mask.into_iter().collect());
    template_update.modified = now_string;
    template_update.revision += 1;
    created.push(child);
    updated.push(template_update);
}

/// Computes the changes needed to apply Taskwarrior-style recurrence:
/// expires pending tasks whose `until` is in the past, creates missing child
/// instances for recurring templates, and updates template masks.
pub fn plan_recurrence(tasks: &[Task], ctx: &TimeContext, limit: i64) -> RecurrenceRefresh {
    let now_string = format_utc(ctx.now);
    let mut refresh = RecurrenceRefresh::default();

    for task in tasks {
        if task.status == TaskStatus::Pending {
            if let Some(until) = parse_stored_date(task.until.as_deref(), ctx) {
                if until < ctx.now {
                    let mut expired = task.clone();
                    expired.status = TaskStatus::Deleted;
                    if expired.end.is_none() {
                        expired.end = Some(now_string.clone());
                    }
                    expired.modified = now_string.clone();
                    expired.revision += 1;
                    refresh.updated.push(expired);
                }
            }
        }
    }

    let mut templates: Vec<&Task> = tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Recurring)
        .collect();
    templates.sort_by_key(|t| t.id);

    for template in templates {
        if template.rtype.as_deref() == Some("chained") {
            plan_chained(
                template,
                tasks,
                ctx,
                &mut refresh.updated,
                &mut refresh.created,
            );
            continue;
        }
        let Some(due_dates) = generate_due_dates(template, ctx, limit) else {
            let mut depleted = template.clone();
            depleted.status = TaskStatus::Deleted;
            if depleted.end.is_none() {
                depleted.end = Some(now_string.clone());
            }
            depleted.modified = now_string.clone();
            depleted.revision += 1;
            refresh.updated.push(depleted);
            continue;
        };
        let mut mask = template.mask.clone().unwrap_or_default();
        let mut changed = false;
        for (index, due) in due_dates.iter().enumerate() {
            if mask.chars().count() <= index {
                let child = build_recurrence_child(template, *due, index, ctx);
                let ch = mask_char(child.status);
                mask.push(ch);
                refresh.created.push(child);
                changed = true;
            }
        }
        if changed {
            let mut updated_template = template.clone();
            updated_template.mask = Some(mask);
            updated_template.modified = now_string.clone();
            updated_template.revision += 1;
            refresh.updated.push(updated_template);
        }
    }
    refresh
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use chrono_tz::UTC;

    fn template(due: &str) -> Task {
        Task {
            uuid: Uuid::from_u128(1),
            id: 1,
            description: "water plants".into(),
            status: TaskStatus::Recurring,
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
            imask: None,
            parent: None,
            tags: vec!["home".into()],
            annotations: Vec::new(),
            depends: Vec::new(),
            udas: Default::default(),
            revision: 1,
        }
    }

    #[test]
    fn plan_creates_past_and_future_children_like_taskwarrior() {
        let ctx = TimeContext::new(Utc.with_ymd_and_hms(2026, 1, 10, 12, 0, 0).unwrap(), UTC);
        let t = template("2026-01-09T00:00:00Z");
        let refresh = plan_recurrence(&[t.clone()], &ctx, 1);
        assert_eq!(refresh.created.len(), 3);
        assert_eq!(
            refresh.created[0].due.as_deref(),
            Some("2026-01-09T00:00:00Z")
        );
        assert_eq!(
            refresh.created[1].due.as_deref(),
            Some("2026-01-10T00:00:00Z")
        );
        assert_eq!(
            refresh.created[2].due.as_deref(),
            Some("2026-01-11T00:00:00Z")
        );
        assert_eq!(refresh.created[0].status, TaskStatus::Pending);
        assert_eq!(refresh.created[0].parent, Some(t.uuid));
        assert_eq!(refresh.created[0].imask, Some(0));
        assert_eq!(refresh.updated[0].mask.as_deref(), Some("---"));
    }

    #[test]
    fn next_daily_instance_is_in_the_future() {
        // With due in the future and limit 1, only the due date itself is generated.
        let ctx = TimeContext::new(Utc.with_ymd_and_hms(2026, 1, 10, 12, 0, 0).unwrap(), UTC);
        let t = template("2026-01-11T09:00:00Z");
        let refresh = plan_recurrence(&[t], &ctx, 1);
        assert_eq!(refresh.created.len(), 1);
        assert_eq!(
            refresh.created[0].due.as_deref(),
            Some("2026-01-11T09:00:00Z")
        );
    }

    #[test]
    fn mask_updates_on_child_completion_and_deletion() {
        let ctx = TimeContext::new(Utc.with_ymd_and_hms(2026, 1, 10, 12, 0, 0).unwrap(), UTC);
        let mut parent = template("2026-01-10T00:00:00Z");
        parent.mask = Some("--".into());
        let mut child = build_recurrence_child(&parent, ctx.now, 0, &ctx);
        child.status = TaskStatus::Completed;
        assert!(update_recurrence_mask(&child, &mut parent));
        assert_eq!(parent.mask.as_deref(), Some("+-"));
        child.status = TaskStatus::Deleted;
        assert!(update_recurrence_mask(&child, &mut parent));
        assert_eq!(parent.mask.as_deref(), Some("X-"));
    }

    #[test]
    fn until_bound_marks_depleted_template_deleted() {
        let ctx = TimeContext::new(Utc.with_ymd_and_hms(2026, 1, 10, 12, 0, 0).unwrap(), UTC);
        let mut t = template("2026-01-12T09:00:00Z");
        t.until = Some("2026-01-11T10:00:00Z".into());
        t.mask = Some("+".into());
        let refresh = plan_recurrence(&[t.clone()], &ctx, 1);
        assert!(refresh.created.is_empty());
        assert_eq!(refresh.updated[0].status, TaskStatus::Deleted);
    }

    #[test]
    fn until_expires_pending_tasks() {
        let ctx = TimeContext::new(Utc.with_ymd_and_hms(2026, 1, 10, 12, 0, 0).unwrap(), UTC);
        let mut child = build_recurrence_child(&template("2026-01-09T00:00:00Z"), ctx.now, 0, &ctx);
        child.until = Some("2026-01-10T00:00:00Z".into());
        let refresh = plan_recurrence(&[child], &ctx, 1);
        assert_eq!(refresh.updated.len(), 1);
        assert_eq!(refresh.updated[0].status, TaskStatus::Deleted);
    }

    #[test]
    fn parses_recurrence_periods() {
        assert_eq!(parse_recur_period("2w"), Some(Duration::weeks(2)));
        assert_eq!(parse_recur_period("monthly"), Some(Duration::days(30)));
        assert_eq!(parse_recur_period("3mo"), Some(Duration::days(90)));
        assert_eq!(parse_recur_period("P1D"), Some(Duration::days(1)));
        assert_eq!(parse_recur_period("nonsense"), None);
    }

    #[test]
    fn monthly_recurrence_clamps_day_and_preserves_time() {
        let current = Utc.with_ymd_and_hms(2026, 1, 31, 9, 30, 0).unwrap();
        assert_eq!(
            next_recurrence_date(current, "monthly", UTC),
            Some(Utc.with_ymd_and_hms(2026, 2, 28, 9, 30, 0).unwrap())
        );
        assert_eq!(
            next_recurrence_date(
                Utc.with_ymd_and_hms(2024, 1, 31, 9, 30, 0).unwrap(),
                "monthly",
                UTC
            ),
            Some(Utc.with_ymd_and_hms(2024, 2, 29, 9, 30, 0).unwrap())
        );
    }

    #[test]
    fn weekdays_skips_weekend() {
        let friday = Utc.with_ymd_and_hms(2026, 1, 9, 9, 0, 0).unwrap();
        assert_eq!(
            next_recurrence_date(friday, "weekdays", UTC),
            Some(Utc.with_ymd_and_hms(2026, 1, 12, 9, 0, 0).unwrap())
        );
    }
}
