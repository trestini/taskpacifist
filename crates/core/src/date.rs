use chrono::{
    DateTime, Datelike, Duration, LocalResult, NaiveDate, NaiveDateTime, NaiveTime, SecondsFormat,
    TimeZone, Timelike, Utc, Weekday,
};
use chrono_tz::Tz;

#[derive(Debug, Clone, Copy)]
pub struct TimeContext {
    pub now: DateTime<Utc>,
    pub tz: Tz,
}

impl TimeContext {
    pub fn new(now: DateTime<Utc>, tz: Tz) -> Self {
        Self { now, tz }
    }

    pub fn local_now(&self) -> DateTime<Tz> {
        self.now.with_timezone(&self.tz)
    }
}

pub fn parse_timezone(name: &str) -> Result<Tz, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Ok(chrono_tz::UTC);
    }
    trimmed
        .parse::<Tz>()
        .map_err(|_| format!("unknown time zone '{trimmed}'"))
}

pub fn format_utc(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Secs, true)
}

pub fn format_compact(dt: DateTime<Utc>) -> String {
    dt.format("%Y%m%dT%H%M%SZ").to_string()
}

fn local_to_utc(date: NaiveDate, time: NaiveTime, tz: Tz) -> Result<DateTime<Utc>, String> {
    let naive = NaiveDateTime::new(date, time);
    match tz.from_local_datetime(&naive) {
        LocalResult::Single(dt) => Ok(dt.with_timezone(&Utc)),
        LocalResult::Ambiguous(dt, _) => Ok(dt.with_timezone(&Utc)),
        LocalResult::None => Err("local time does not exist in the selected time zone".into()),
    }
}

fn local_date(ctx: &TimeContext) -> NaiveDate {
    ctx.local_now().date_naive()
}

fn parse_time_of_day(input: &str) -> Option<NaiveTime> {
    let s = input.trim().to_ascii_lowercase();
    if let Some(rest) = s.strip_suffix("am").or_else(|| s.strip_suffix("pm")) {
        let pm = s.ends_with("pm");
        let (h, m) = if let Some((h, m)) = rest.split_once(':') {
            (h.parse::<u32>().ok()?, m.parse::<u32>().ok()?)
        } else {
            (rest.parse::<u32>().ok()?, 0)
        };
        if h == 0 || h > 12 || m > 59 {
            return None;
        }
        let hour = if pm {
            if h == 12 { 12 } else { h + 12 }
        } else if h == 12 {
            0
        } else {
            h
        };
        return NaiveTime::from_hms_opt(hour, m, 0);
    }
    if let Some((h, m)) = s.split_once(':') {
        let h: u32 = h.parse().ok()?;
        let m: u32 = m.parse().ok()?;
        return NaiveTime::from_hms_opt(h, m, 0);
    }
    None
}

fn end_of_day(_date: NaiveDate) -> NaiveTime {
    NaiveTime::from_hms_opt(23, 59, 59).expect("valid time")
}

fn week_start(date: NaiveDate) -> NaiveDate {
    let days = match date.weekday() {
        Weekday::Mon => 0,
        Weekday::Tue => 1,
        Weekday::Wed => 2,
        Weekday::Thu => 3,
        Weekday::Fri => 4,
        Weekday::Sat => 5,
        Weekday::Sun => 6,
    };
    date - Duration::days(days)
}

fn parse_weekday(input: &str) -> Option<Weekday> {
    match input.to_ascii_lowercase().as_str() {
        "mon" | "monday" => Some(Weekday::Mon),
        "tue" | "tues" | "tuesday" => Some(Weekday::Tue),
        "wed" | "wednesday" => Some(Weekday::Wed),
        "thu" | "thur" | "thurs" | "thursday" => Some(Weekday::Thu),
        "fri" | "friday" => Some(Weekday::Fri),
        "sat" | "saturday" => Some(Weekday::Sat),
        "sun" | "sunday" => Some(Weekday::Sun),
        _ => None,
    }
}

fn start_of_quarter(date: NaiveDate) -> Option<NaiveDate> {
    let month = ((date.month() - 1) / 3) * 3 + 1;
    NaiveDate::from_ymd_opt(date.year(), month, 1)
}

fn parse_duration(input: &str) -> Option<Duration> {
    let s = input.trim().to_ascii_lowercase();
    let s = s.strip_prefix("in ").map(str::trim).unwrap_or(&s);
    let (sign, s) = if let Some(rest) = s.strip_prefix('-') {
        (-1i64, rest)
    } else if let Some(rest) = s.strip_prefix('+') {
        (1i64, rest)
    } else {
        (1i64, s)
    };
    let split = s.find(|c: char| !c.is_ascii_digit())?;
    if split == 0 {
        return None;
    }
    let value: i64 = s[..split].parse().ok()?;
    let unit = s[split..].trim();
    let seconds = match unit {
        "s" | "sec" | "secs" | "second" | "seconds" => value,
        "min" | "mins" | "minute" | "minutes" => value.checked_mul(60)?,
        "h" | "hr" | "hrs" | "hour" | "hours" => value.checked_mul(3600)?,
        "d" | "day" | "days" => value.checked_mul(86_400)?,
        "w" | "wk" | "wks" | "week" | "weeks" => value.checked_mul(7 * 86_400)?,
        "m" | "mo" | "mon" | "month" | "months" => value.checked_mul(30 * 86_400)?,
        "q" | "quarter" | "quarters" => value.checked_mul(91 * 86_400)?,
        "y" | "yr" | "yrs" | "year" | "years" => value.checked_mul(365 * 86_400)?,
        _ => return None,
    };
    Duration::try_seconds(sign * seconds)
}

/// Parses an RFC 3339 timestamp, Taskwarrior compact timestamp, or a
/// Taskwarrior-style natural language date expression.
pub fn parse_datetime(input: &str, ctx: &TimeContext) -> Result<DateTime<Utc>, String> {
    let raw = input.trim();
    if raw.is_empty() {
        return Err("empty date".into());
    }

    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        return Ok(dt.with_timezone(&Utc));
    }
    if let Ok(naive) = NaiveDateTime::parse_from_str(raw, "%Y%m%dT%H%M%SZ") {
        return Ok(Utc.from_utc_datetime(&naive));
    }
    if let Ok(naive) = NaiveDateTime::parse_from_str(raw, "%Y%m%dT%H%M%S") {
        return Ok(Utc.from_utc_datetime(&naive));
    }
    if let Ok(naive) = NaiveDateTime::parse_from_str(raw, "%Y-%m-%dT%H:%M:%S") {
        return local_to_utc(naive.date(), naive.time(), ctx.tz);
    }
    if let Ok(naive) = NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S") {
        return local_to_utc(naive.date(), naive.time(), ctx.tz);
    }
    if let Ok(naive) = NaiveDateTime::parse_from_str(raw, "%Y-%m-%dT%H:%M") {
        return local_to_utc(naive.date(), naive.time(), ctx.tz);
    }
    if let Ok(date) = NaiveDate::parse_from_str(raw, "%Y-%m-%d") {
        return local_to_utc(
            date,
            NaiveTime::from_hms_opt(0, 0, 0).expect("valid"),
            ctx.tz,
        );
    }
    if let Ok(date) = NaiveDate::parse_from_str(raw, "%Y%m%d") {
        return local_to_utc(
            date,
            NaiveTime::from_hms_opt(0, 0, 0).expect("valid"),
            ctx.tz,
        );
    }

    let lower = raw.to_ascii_lowercase();
    // "tomorrow 10:00", "today 5pm"
    if let Some((head, tail)) = lower.split_once(' ') {
        let head = head.trim();
        let tail = tail.trim();
        if let Some(time) = parse_time_of_day(tail) {
            let base = local_date(ctx);
            let date = match head {
                "today" => Some(base),
                "tomorrow" => Some(base + Duration::days(1)),
                "yesterday" => Some(base - Duration::days(1)),
                _ => None,
            };
            if let Some(date) = date {
                return local_to_utc(date, time, ctx.tz);
            }
        }
    }

    let base_date = local_date(ctx);
    let midnight = NaiveTime::from_hms_opt(0, 0, 0).expect("valid");
    match lower.as_str() {
        "now" => return Ok(ctx.now),
        "today" => return local_to_utc(base_date, midnight, ctx.tz),
        "tomorrow" => return local_to_utc(base_date + Duration::days(1), midnight, ctx.tz),
        "yesterday" => return local_to_utc(base_date - Duration::days(1), midnight, ctx.tz),
        "eod" | "end-of-day" => return local_to_utc(base_date, end_of_day(base_date), ctx.tz),
        "sow" | "start-of-week" => {
            return local_to_utc(week_start(base_date), midnight, ctx.tz);
        }
        "eow" | "end-of-week" => {
            let start = week_start(base_date);
            let end = start + Duration::days(6);
            return local_to_utc(end, end_of_day(end), ctx.tz);
        }
        "som" | "start-of-month" => {
            let start = NaiveDate::from_ymd_opt(base_date.year(), base_date.month(), 1)
                .ok_or_else(|| "date out of range".to_string())?;
            return local_to_utc(start, midnight, ctx.tz);
        }
        "eom" | "end-of-month" => {
            let (y, m) = (base_date.year(), base_date.month());
            let first_next = if m == 12 {
                NaiveDate::from_ymd_opt(y + 1, 1, 1)
            } else {
                NaiveDate::from_ymd_opt(y, m + 1, 1)
            }
            .ok_or_else(|| "date out of range".to_string())?;
            let end = first_next - Duration::days(1);
            return local_to_utc(end, end_of_day(end), ctx.tz);
        }
        "soq" | "start-of-quarter" => {
            let start =
                start_of_quarter(base_date).ok_or_else(|| "date out of range".to_string())?;
            return local_to_utc(start, midnight, ctx.tz);
        }
        "eoq" | "end-of-quarter" => {
            let start =
                start_of_quarter(base_date).ok_or_else(|| "date out of range".to_string())?;
            let next = start + Duration::days(92);
            let next_quarter =
                start_of_quarter(next).ok_or_else(|| "date out of range".to_string())?;
            let end = next_quarter - Duration::days(1);
            return local_to_utc(end, end_of_day(end), ctx.tz);
        }
        "soy" | "start-of-year" => {
            let start = NaiveDate::from_ymd_opt(base_date.year(), 1, 1)
                .ok_or_else(|| "date out of range".to_string())?;
            return local_to_utc(start, midnight, ctx.tz);
        }
        "eoy" | "end-of-year" => {
            let end = NaiveDate::from_ymd_opt(base_date.year(), 12, 31)
                .ok_or_else(|| "date out of range".to_string())?;
            return local_to_utc(end, end_of_day(end), ctx.tz);
        }
        _ => {}
    }

    if let Some(weekday) = parse_weekday(&lower) {
        let today_idx = base_date.weekday().num_days_from_monday() as i64;
        let target_idx = weekday.num_days_from_monday() as i64;
        let mut ahead = (target_idx - today_idx).rem_euclid(7);
        if ahead == 0 {
            ahead = 7;
        }
        let date = base_date + Duration::days(ahead);
        return local_to_utc(date, midnight, ctx.tz);
    }

    if let Some(time) = parse_time_of_day(&lower) {
        return local_to_utc(base_date, time, ctx.tz);
    }

    if let Some(duration) = parse_duration(&lower) {
        return ctx
            .now
            .checked_add_signed(duration)
            .ok_or_else(|| "date out of range".to_string());
    }

    Err(format!(
        "'{raw}' is not a valid date in the 'Y-M-D' format."
    ))
}

pub fn start_of_day_local(date: NaiveDate, ctx: &TimeContext) -> DateTime<Utc> {
    local_to_utc(
        date,
        NaiveTime::from_hms_opt(0, 0, 0).expect("valid"),
        ctx.tz,
    )
    .unwrap_or(ctx.now)
}

pub fn end_of_day_local(date: NaiveDate, ctx: &TimeContext) -> DateTime<Utc> {
    local_to_utc(date, end_of_day(date), ctx.tz).unwrap_or(ctx.now)
}

#[allow(dead_code)]
pub fn hour_truncate(dt: DateTime<Utc>) -> DateTime<Utc> {
    dt.with_minute(0)
        .and_then(|d| d.with_second(0))
        .and_then(|d| d.with_nanosecond(0))
        .unwrap_or(dt)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> TimeContext {
        let now = DateTime::parse_from_rfc3339("2026-12-17T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        TimeContext::new(now, chrono_tz::UTC)
    }

    #[test]
    fn parses_rfc3339_and_compact() {
        let c = ctx();
        assert_eq!(
            format_utc(parse_datetime("2026-12-18T15:00:00Z", &c).unwrap()),
            "2026-12-18T15:00:00Z"
        );
        assert_eq!(
            format_utc(parse_datetime("20261218T150000Z", &c).unwrap()),
            "2026-12-18T15:00:00Z"
        );
    }

    #[test]
    fn parses_relative_expressions() {
        let c = ctx();
        assert_eq!(
            format_utc(parse_datetime("tomorrow", &c).unwrap()),
            "2026-12-18T00:00:00Z"
        );
        assert_eq!(
            format_utc(parse_datetime("2d", &c).unwrap()),
            "2026-12-19T12:00:00Z"
        );
        assert_eq!(
            format_utc(parse_datetime("tomorrow 10am", &c).unwrap()),
            "2026-12-18T10:00:00Z"
        );
    }
}
