//! Pure schedule parser, Howard Hinnant UTC calendar math, and next-tick calculator.

use super::RoutineScheduleKind;

/// Maximum absolute day offset accepted by [`civil_from_days`] (~2.147B years, bounded inside `i32`).
const MAX_CIVIL_DAYS_ABS: i64 = 784_351_576_000;

/// Convert days since 1970-01-01 UTC into `(year, month, day)` (Howard Hinnant's algorithm).
pub fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let clamped = days.clamp(-MAX_CIVIL_DAYS_ABS, MAX_CIVIL_DAYS_ABS);
    let z = clamped + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u32;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = i64::from(yoe) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = (y + if m <= 2 { 1 } else { 0 }).clamp(i64::from(i32::MIN), i64::from(i32::MAX));
    (year as i32, m, d)
}

/// Validation or schedule parsing error.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{detail}")]
pub struct RoutineValidationError {
    pub detail: String,
}

impl RoutineValidationError {
    pub fn new(detail: impl Into<String>) -> Self {
        Self {
            detail: detail.into(),
        }
    }
}

/// Parsed and validated 5-field UTC cron specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronSpec {
    canonical: String,
    minutes: u64, // bits 0..=59
    hours: u32,   // bits 0..=23
    doms: u32,    // bits 1..=31
    months: u16,  // bits 1..=12
    dows: u8,     // bits 0..=6 (0 = Sunday)
    dom_unrestricted: bool,
    dow_unrestricted: bool,
}

impl CronSpec {
    pub fn parse(raw: &str) -> Result<Self, RoutineValidationError> {
        let fields: Vec<&str> = raw.split_whitespace().collect();
        if fields.len() != 5 {
            return Err(RoutineValidationError::new(
                "cron schedule must have exactly 5 fields: 'min hour dom mon dow'",
            ));
        }
        let (minutes, _) = parse_cron_field(fields[0], 0, 59, CronFieldNames::None)?;
        let (hours, _) = parse_cron_field(fields[1], 0, 23, CronFieldNames::None)?;
        let (doms, dom_wildcard) = parse_cron_field(fields[2], 1, 31, CronFieldNames::None)?;
        let (months, _) = parse_cron_field(fields[3], 1, 12, CronFieldNames::Months)?;
        let (raw_dows, dow_wildcard) = parse_cron_field(fields[4], 0, 7, CronFieldNames::Weekdays)?;

        // Treat full-range spans (`1-31` and `0-6`) as unrestricted, matching `*`.
        const ALL_DOM_MASK: u64 = ((1u64 << 32) - 1) ^ 1;
        const ALL_DOW_MASK: u8 = 0b0111_1111;
        let dom_unrestricted = dom_wildcard || doms == ALL_DOM_MASK;

        // Map 7 (Sunday) to bit 0.
        let mut dows = (raw_dows & u64::from(ALL_DOW_MASK)) as u8;
        if (raw_dows & (1 << 7)) != 0 {
            dows |= 1 << 0;
        }
        let dow_unrestricted = dow_wildcard || dows == ALL_DOW_MASK;

        // Reject impossible calendar combinations like Feb 30/31 or Apr 31 when dom is restricted.
        if !dom_unrestricted
            && (dow_unrestricted || raw_dows == 0)
            && !has_any_valid_month_day(months as u16, doms as u32)
        {
            return Err(RoutineValidationError::new(
                "cron schedule specifies a day-of-month that never occurs in the selected months",
            ));
        }

        Ok(Self {
            canonical: fields.join(" "),
            minutes,
            hours: hours as u32,
            doms: doms as u32,
            months: months as u16,
            dows,
            dom_unrestricted,
            dow_unrestricted,
        })
    }

    fn matches_minute(&self, minute: u32) -> bool {
        minute < 60 && (self.minutes & (1u64 << minute)) != 0
    }

    fn matches_hour(&self, hour: u32) -> bool {
        hour < 24 && (self.hours & (1u32 << hour)) != 0
    }

    fn matches_month(&self, month: u32) -> bool {
        (1..=12).contains(&month) && (self.months & (1u16 << month)) != 0
    }

    fn matches_day(&self, dom: u32, dow: u32) -> bool {
        let dom_ok = (1..=31).contains(&dom) && (self.doms & (1u32 << dom)) != 0;
        let dow_ok = dow < 7 && (self.dows & (1u8 << dow)) != 0;
        if !self.dom_unrestricted && !self.dow_unrestricted {
            dom_ok || dow_ok
        } else {
            dom_ok && dow_ok
        }
    }

    /// Next matching UTC timestamp in milliseconds strictly after `now_ms`.
    pub fn next_after_ms(&self, now_ms: i64) -> Option<i64> {
        // Start at the next whole minute strictly after `now_ms`.
        let start_min = now_ms.div_euclid(60_000).saturating_add(1).max(0);
        // Search up to 5 years ahead (covers leap-year Feb 29 schedules).
        let max_min = start_min.saturating_add(5 * 366 * 1440);
        let mut cur_min = start_min;

        while cur_min <= max_min {
            let days = cur_min.div_euclid(1440);
            let rem_min = cur_min.rem_euclid(1440) as u32;
            let hour = rem_min / 60;
            let minute = rem_min % 60;
            let (year, month, day) = civil_from_days(days);
            let dow = weekday_from_days(days);

            if !self.matches_month(month) {
                let (next_year, next_month) = if month >= 12 {
                    (year + 1, 1)
                } else {
                    (year, month + 1)
                };
                cur_min = days_from_civil(next_year, next_month, 1) * 1440;
                continue;
            }

            if !self.matches_day(day, dow) {
                cur_min = (days + 1) * 1440;
                continue;
            }

            if !self.matches_hour(hour) {
                cur_min = days * 1440 + i64::from(hour + 1) * 60;
                continue;
            }

            if !self.matches_minute(minute) {
                cur_min += 1;
                continue;
            }

            return Some(cur_min.saturating_mul(60_000));
        }
        None
    }
}

#[derive(Clone, Copy)]
enum CronFieldNames {
    None,
    Months,
    Weekdays,
}

fn has_any_valid_month_day(months: u16, doms: u32) -> bool {
    let max_days_per_month: [u32; 13] = [0, 31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    for m in 1..=12u32 {
        if (months & (1u16 << m)) == 0 {
            continue;
        }
        let max_d = max_days_per_month[m as usize];
        for d in 1..=max_d {
            if (doms & (1u32 << d)) != 0 {
                return true;
            }
        }
    }
    false
}

fn parse_cron_field(
    field: &str,
    min: u32,
    max: u32,
    names: CronFieldNames,
) -> Result<(u64, bool), RoutineValidationError> {
    let trimmed = field.trim();
    if trimmed.is_empty() {
        return Err(RoutineValidationError::new("empty cron field"));
    }
    let unrestricted = trimmed == "*";
    let mut mask = 0u64;
    for part in trimmed.split(',') {
        let part = part.trim();
        if part.is_empty() {
            return Err(RoutineValidationError::new(format!(
                "invalid cron field segment in '{field}'"
            )));
        }
        let (range_part, step) = if let Some((lhs, rhs)) = part.split_once('/') {
            let step: u32 = rhs.parse().map_err(|_| {
                RoutineValidationError::new(format!("invalid cron step '/{rhs}' in '{field}'"))
            })?;
            if step == 0 || step > max {
                return Err(RoutineValidationError::new(format!(
                    "cron step must be between 1 and {max} in '{field}'"
                )));
            }
            (lhs, step)
        } else {
            (part, 1)
        };

        let (start, end) = if range_part == "*" {
            (min, max)
        } else if let Some((a, b)) = range_part.split_once('-') {
            let start = parse_cron_atom(a, min, max, names)?;
            let end = parse_cron_atom(b, min, max, names)?;
            if start > end {
                return Err(RoutineValidationError::new(format!(
                    "cron range start {start} exceeds end {end} in '{field}'"
                )));
            }
            (start, end)
        } else {
            let val = parse_cron_atom(range_part, min, max, names)?;
            if part.contains('/') {
                (val, max)
            } else {
                (val, val)
            }
        };

        let mut v = start;
        while v <= end {
            mask |= 1u64 << v;
            v = v.saturating_add(step);
        }
    }
    if mask == 0 {
        return Err(RoutineValidationError::new(format!(
            "cron field '{field}' matched no values"
        )));
    }
    Ok((mask, unrestricted))
}

fn parse_cron_atom(
    atom: &str,
    min: u32,
    max: u32,
    names: CronFieldNames,
) -> Result<u32, RoutineValidationError> {
    let lower = atom.trim().to_ascii_lowercase();
    let val = match names {
        CronFieldNames::Months => match lower.as_str() {
            "jan" => Some(1),
            "feb" => Some(2),
            "mar" => Some(3),
            "apr" => Some(4),
            "may" => Some(5),
            "jun" => Some(6),
            "jul" => Some(7),
            "aug" => Some(8),
            "sep" => Some(9),
            "oct" => Some(10),
            "nov" => Some(11),
            "dec" => Some(12),
            _ => None,
        },
        CronFieldNames::Weekdays => parse_weekday_token(&lower),
        CronFieldNames::None => None,
    };
    let parsed = match val {
        Some(v) => v,
        None => lower.parse::<u32>().map_err(|_| {
            RoutineValidationError::new(format!(
                "invalid cron value '{atom}' (expected {min}..={max})"
            ))
        })?,
    };
    if parsed < min || parsed > max {
        return Err(RoutineValidationError::new(format!(
            "cron value {parsed} out of range ({min}..={max})"
        )));
    }
    Ok(parsed)
}

fn parse_weekday_token(lower: &str) -> Option<u32> {
    match lower {
        "0" | "7" | "sun" | "sunday" | "dim" | "dimanche" => Some(0),
        "1" | "mon" | "monday" | "lun" | "lundi" => Some(1),
        "2" | "tue" | "tues" | "tuesday" | "mar" | "mardi" => Some(2),
        "3" | "wed" | "wednesday" | "mer" | "mercredi" => Some(3),
        "4" | "thu" | "thur" | "thurs" | "thursday" | "jeu" | "jeudi" => Some(4),
        "5" | "fri" | "friday" | "ven" | "vendredi" => Some(5),
        "6" | "sat" | "saturday" | "sam" | "samedi" => Some(6),
        _ => None,
    }
}

pub fn weekday_short_label(dow: u32) -> &'static str {
    match dow % 7 {
        0 => "Sun",
        1 => "Mon",
        2 => "Tue",
        3 => "Wed",
        4 => "Thu",
        5 => "Fri",
        _ => "Sat",
    }
}

/// Validated schedule specification for a routine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoutineScheduleSpec {
    /// Fixed interval in minutes (`1..=10080`).
    Interval { minutes: u32 },
    /// Daily at `hour:minute` UTC.
    Daily { hour: u32, minute: u32 },
    /// Weekly on `dow` (`0` = Sunday .. `6` = Saturday) at `hour:minute` UTC.
    Weekly { dow: u32, hour: u32, minute: u32 },
    /// 5-field UTC cron expression.
    Cron(CronSpec),
    /// One-shot UTC epoch milliseconds.
    Once { at_ms: i64 },
}

impl RoutineScheduleSpec {
    pub fn parse(
        kind: RoutineScheduleKind,
        raw_expr: &str,
    ) -> Result<Self, RoutineValidationError> {
        let trimmed = raw_expr.trim();
        if trimmed.is_empty() {
            return Err(RoutineValidationError::new(
                "schedule_expr must not be empty",
            ));
        }
        match kind {
            RoutineScheduleKind::Interval => {
                let minutes = parse_interval_minutes(trimmed)?;
                Ok(Self::Interval { minutes })
            }
            RoutineScheduleKind::Daily => {
                let (hour, minute) = parse_hh_mm(trimmed)?;
                Ok(Self::Daily { hour, minute })
            }
            RoutineScheduleKind::Weekly => {
                let (dow, hour, minute) = parse_weekly_expr(trimmed)?;
                Ok(Self::Weekly { dow, hour, minute })
            }
            RoutineScheduleKind::Cron => {
                let spec = CronSpec::parse(trimmed)?;
                Ok(Self::Cron(spec))
            }
            RoutineScheduleKind::Once => {
                let at_ms = parse_once_utc_ms(trimmed)?;
                Ok(Self::Once { at_ms })
            }
        }
    }

    pub fn kind(&self) -> RoutineScheduleKind {
        match self {
            Self::Interval { .. } => RoutineScheduleKind::Interval,
            Self::Daily { .. } => RoutineScheduleKind::Daily,
            Self::Weekly { .. } => RoutineScheduleKind::Weekly,
            Self::Cron(_) => RoutineScheduleKind::Cron,
            Self::Once { .. } => RoutineScheduleKind::Once,
        }
    }

    /// Canonical normalized string stored in `crew_routines.schedule_expr`.
    pub fn canonical_expr(&self) -> String {
        match self {
            Self::Interval { minutes } => minutes.to_string(),
            Self::Daily { hour, minute } => format!("{hour:02}:{minute:02}"),
            Self::Weekly { dow, hour, minute } => format!("{dow} {hour:02}:{minute:02}"),
            Self::Cron(spec) => spec.canonical.clone(),
            Self::Once { at_ms } => format_iso_utc_minute(*at_ms),
        }
    }

    /// Compact human-readable schedule badge shown in the Routines Console.
    pub fn human_label(&self) -> String {
        match self {
            Self::Interval { minutes } => {
                if *minutes % 1440 == 0 {
                    let days = *minutes / 1440;
                    if days == 1 {
                        "Every 24h".to_string()
                    } else {
                        format!("Every {days}d")
                    }
                } else if *minutes % 60 == 0 {
                    let hours = *minutes / 60;
                    format!("Every {hours}h")
                } else {
                    format!("Every {minutes}m")
                }
            }
            Self::Daily { hour, minute } => format!("Daily · {hour:02}:{minute:02} UTC"),
            Self::Weekly { dow, hour, minute } => {
                format!("{} · {hour:02}:{minute:02} UTC", weekday_short_label(*dow))
            }
            Self::Cron(spec) => format!("Cron · {}", spec.canonical),
            Self::Once { at_ms } => format!("Once · {}", format_utc_timestamp_short(*at_ms)),
        }
    }

    /// Next scheduled run in UTC milliseconds strictly after `now_ms`.
    /// For `Once { at_ms }`, returns `Some(at_ms)` when created/resumed (even if `at_ms <= now_ms`
    /// so an immediately due one-shot routine runs once), and `None` after completion.
    pub fn initial_next_run_ms(&self, now_ms: i64) -> Option<i64> {
        match self {
            Self::Once { at_ms } => Some(*at_ms),
            _ => self.next_recurring_after_ms(now_ms),
        }
    }

    /// Next recurring slot strictly after `now_ms` (`None` for `Once`).
    pub fn next_recurring_after_ms(&self, now_ms: i64) -> Option<i64> {
        match self {
            Self::Interval { minutes } => {
                let delta_ms = i64::from(*minutes).saturating_mul(60_000);
                Some(now_ms.saturating_add(delta_ms))
            }
            Self::Daily { hour, minute } => {
                let cron = CronSpec::parse(&format!("{minute} {hour} * * *")).ok()?;
                cron.next_after_ms(now_ms)
            }
            Self::Weekly { dow, hour, minute } => {
                let cron = CronSpec::parse(&format!("{minute} {hour} * * {dow}")).ok()?;
                cron.next_after_ms(now_ms)
            }
            Self::Cron(spec) => spec.next_after_ms(now_ms),
            Self::Once { .. } => None,
        }
    }
}

fn parse_interval_minutes(raw: &str) -> Result<u32, RoutineValidationError> {
    let lower = raw.trim().to_ascii_lowercase();
    let minutes: u32 = if let Some(num) = lower
        .strip_suffix("min")
        .or_else(|| lower.strip_suffix('m'))
    {
        num.trim().parse().map_err(|_| {
            RoutineValidationError::new(
                "interval minutes must be a positive integer (e.g. '30' or '30m')",
            )
        })?
    } else if let Some(num) = lower.strip_suffix("hr").or_else(|| lower.strip_suffix('h')) {
        let hours: u32 = num.trim().parse().map_err(|_| {
            RoutineValidationError::new("interval hours must be a positive integer (e.g. '2h')")
        })?;
        hours.saturating_mul(60)
    } else if let Some(num) = lower.strip_suffix('d') {
        let days: u32 = num.trim().parse().map_err(|_| {
            RoutineValidationError::new("interval days must be a positive integer (e.g. '1d')")
        })?;
        days.saturating_mul(1440)
    } else {
        lower.parse().map_err(|_| {
            RoutineValidationError::new(
                "interval schedule_expr must be minutes (1..=10080) or shorthand like '30m', '2h', '1d'",
            )
        })?
    };

    if !(1..=10_080).contains(&minutes) {
        return Err(RoutineValidationError::new(
            "interval must be between 1 minute and 10080 minutes (7 days)",
        ));
    }
    Ok(minutes)
}

fn parse_hh_mm(raw: &str) -> Result<(u32, u32), RoutineValidationError> {
    let cleaned = raw
        .trim()
        .strip_suffix("UTC")
        .or_else(|| raw.trim().strip_suffix("utc"))
        .or_else(|| raw.trim().strip_suffix('Z'))
        .or_else(|| raw.trim().strip_suffix('z'))
        .unwrap_or(raw.trim())
        .trim();
    let Some((h_str, m_str)) = cleaned.split_once(':') else {
        return Err(RoutineValidationError::new(
            "time must be in 'HH:MM' 24-hour UTC format (e.g. '08:30')",
        ));
    };
    let m_str = m_str.split(':').next().unwrap_or(m_str);
    let hour: u32 = h_str.trim().parse().map_err(|_| {
        RoutineValidationError::new("invalid hour in 'HH:MM' time (expected 00..=23)")
    })?;
    let minute: u32 = m_str.trim().parse().map_err(|_| {
        RoutineValidationError::new("invalid minute in 'HH:MM' time (expected 00..=59)")
    })?;
    if hour > 23 || minute > 59 {
        return Err(RoutineValidationError::new(
            "time out of range: hour must be 00..=23 and minute 00..=59",
        ));
    }
    Ok((hour, minute))
}

fn parse_weekly_expr(raw: &str) -> Result<(u32, u32, u32), RoutineValidationError> {
    let normalized = raw.replace(['@', ','], " ");
    let parts: Vec<&str> = normalized.split_whitespace().collect();
    if parts.len() < 2 {
        return Err(RoutineValidationError::new(
            "weekly schedule_expr must specify weekday and UTC time (e.g. '1 09:00' or 'mon 09:00')",
        ));
    }
    let Some(dow) = parse_weekday_token(&parts[0].to_ascii_lowercase()) else {
        return Err(RoutineValidationError::new(
            "invalid weekday in weekly schedule (use 0..=6 or sun/mon/tue/wed/thu/fri/sat)",
        ));
    };
    let (hour, minute) = parse_hh_mm(parts[1])?;
    Ok((dow, hour, minute))
}

fn parse_once_utc_ms(raw: &str) -> Result<i64, RoutineValidationError> {
    let trimmed = raw.trim();
    if trimmed.chars().all(|c| c.is_ascii_digit()) {
        let val: i64 = trimmed.parse().map_err(|_| {
            RoutineValidationError::new("invalid epoch milliseconds for one-shot schedule")
        })?;
        if val <= 0 {
            return Err(RoutineValidationError::new(
                "one-shot timestamp must be positive",
            ));
        }
        // Accept seconds if 10 digits, or ms if >= 11 digits.
        let ms = if val < 100_000_000_000 {
            val.saturating_mul(1_000)
        } else {
            val
        };
        return Ok(ms);
    }

    // Parse "YYYY-MM-DDTHH:MM", "YYYY-MM-DD HH:MM", "YYYY-MM-DDTHH:MM:SSZ"
    let s = trimmed
        .strip_suffix("UTC")
        .or_else(|| trimmed.strip_suffix("utc"))
        .unwrap_or(trimmed)
        .trim()
        .strip_suffix('Z')
        .or_else(|| trimmed.strip_suffix('z'))
        .unwrap_or(trimmed)
        .trim();
    let Some((date_part, time_part)) = s.split_once('T').or_else(|| s.split_once(' ')) else {
        return Err(RoutineValidationError::new(
            "one-shot schedule_expr must be 'YYYY-MM-DDTHH:MM' in UTC",
        ));
    };
    let date_fields: Vec<&str> = date_part.trim().split('-').collect();
    if date_fields.len() != 3 {
        return Err(RoutineValidationError::new(
            "invalid date in one-shot schedule (expected YYYY-MM-DD)",
        ));
    }
    let year: i32 = date_fields[0]
        .parse()
        .map_err(|_| RoutineValidationError::new("invalid year in one-shot date"))?;
    let month: u32 = date_fields[1]
        .parse()
        .map_err(|_| RoutineValidationError::new("invalid month in one-shot date"))?;
    let day: u32 = date_fields[2]
        .parse()
        .map_err(|_| RoutineValidationError::new("invalid day in one-shot date"))?;
    if !(1970..=2200).contains(&year) || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return Err(RoutineValidationError::new(
            "one-shot date out of valid calendar range",
        ));
    }
    let days = days_from_civil(year, month, day);
    // Verify round-trip so dates like 2026-02-30 are rejected.
    if civil_from_days(days) != (year, month, day) {
        return Err(RoutineValidationError::new(
            "one-shot calendar date does not exist",
        ));
    }
    let (hour, minute) = parse_hh_mm(time_part)?;
    let total_minutes = days * 1440 + i64::from(hour) * 60 + i64::from(minute);
    Ok(total_minutes.saturating_mul(60_000))
}

/// Inverse of [`civil_from_days`]: days since 1970-01-01 UTC.
pub fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let y = i64::from(year) - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u32;
    let m = month;
    let d = day;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + i64::from(doe) - 719_468
}

/// Day of week (`0` = Sunday .. `6` = Saturday) for days since 1970-01-01 (Thursday = 4).
pub fn weekday_from_days(days: i64) -> u32 {
    ((days.rem_euclid(7) + 4) % 7) as u32
}

/// Format epoch milliseconds as `"YYYY-MM-DDTHH:MMZ"`.
pub fn format_iso_utc_minute(ms: i64) -> String {
    let total_min = ms.div_euclid(60_000);
    let days = total_min.div_euclid(1440);
    let rem_min = total_min.rem_euclid(1440) as u32;
    let hour = rem_min / 60;
    let minute = rem_min % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}Z")
}

/// Format epoch milliseconds for `<input type="datetime-local">` (`"YYYY-MM-DDTHH:MM"`).
pub fn format_datetime_local_utc(ms: i64) -> String {
    let total_min = ms.div_euclid(60_000);
    let days = total_min.div_euclid(1440);
    let rem_min = total_min.rem_euclid(1440) as u32;
    let hour = rem_min / 60;
    let minute = rem_min % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}")
}

/// Format epoch milliseconds as compact UI timestamp `"YYYY-MM-DD · HH:MM UTC"`.
pub fn format_utc_timestamp_short(ms: i64) -> String {
    let total_min = ms.div_euclid(60_000);
    let days = total_min.div_euclid(1440);
    let rem_min = total_min.rem_euclid(1440) as u32;
    let hour = rem_min / 60;
    let minute = rem_min % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02} · {hour:02}:{minute:02} UTC")
}

#[cfg(test)]
mod tests {
    use super::CronSpec;

    #[test]
    fn cron_rejects_impossible_calendar_dates_even_with_full_weekday_range() {
        assert!(CronSpec::parse("0 0 30 2 *").is_err());
        assert!(CronSpec::parse("0 0 31 2 0-6").is_err());
        assert!(CronSpec::parse("0 0 31 4 0-6").is_err());
        // Full 1-31 span behaves like `*` and combines via intersection rather than failing.
        assert!(CronSpec::parse("0 0 1-31 2 1").is_ok());
    }
}
