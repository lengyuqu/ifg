//! Timestamp helpers: parse RFC 3339 (the server format) without a date
//! library and render relative ages for interactive output.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Parse `YYYY-MM-DDTHH:MM:SS[.frac](Z|±HH:MM)` into a `SystemTime`.
pub fn parse_rfc3339(text: &str) -> Option<SystemTime> {
    let bytes = text.as_bytes();
    if bytes.len() < 19 || bytes[4] != b'-' || bytes[7] != b'-' || !matches!(bytes[10], b'T' | b' ')
    {
        return None;
    }
    let year: i64 = text.get(0..4)?.parse().ok()?;
    let month: u32 = text.get(5..7)?.parse().ok()?;
    let day: u32 = text.get(8..10)?.parse().ok()?;
    let hour: u32 = text.get(11..13)?.parse().ok()?;
    let minute: u32 = text.get(14..16)?.parse().ok()?;
    let second: u32 = text.get(17..19)?.parse().ok()?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let mut seconds =
        days * 86_400 + i64::from(hour) * 3_600 + i64::from(minute) * 60 + i64::from(second);

    // Timezone suffix: optional fractional seconds, then Z or ±HH:MM.
    let mut idx = 19;
    let mut nanos = 0;
    if bytes.get(idx) == Some(&b'.') {
        idx += 1;
        let start = idx;
        while bytes.get(idx).is_some_and(u8::is_ascii_digit) {
            idx += 1;
        }
        let digits = (idx - start).min(9);
        nanos =
            text.get(start..start + digits)?.parse::<u32>().ok()? * 10_u32.pow(9 - digits as u32);
    }
    let tz = text.get(idx..).unwrap_or("");
    let offset = match tz {
        "" | "Z" | "z" => 0,
        _ if tz.starts_with('+') || tz.starts_with('-') => {
            let sign = if tz.starts_with('-') { -1 } else { 1 };
            let (hours, minutes) = tz.get(1..)?.split_once(':')?;
            let hours = hours.parse::<u8>().ok()?;
            let minutes = minutes.parse::<u8>().ok()?;
            if hours > 23 || minutes > 59 {
                return None;
            }
            sign * (i64::from(hours) * 3_600 + i64::from(minutes) * 60)
        }
        _ => return None,
    };
    seconds -= offset;

    if seconds < 0 {
        return None;
    }
    UNIX_EPOCH.checked_add(Duration::new(seconds as u64, nanos))
}

/// "3m ago"-style age; `None` when the timestamp cannot be parsed.
pub fn relative(iso: &str) -> Option<String> {
    let then = parse_rfc3339(iso)?;
    let now = SystemTime::now();
    let age = now.duration_since(then).unwrap_or(Duration::ZERO);
    let seconds = age.as_secs();
    let text = match seconds {
        0..=59 => "just now".to_string(),
        60..=3_599 => format!("{}m ago", seconds / 60),
        3_600..=86_399 => format!("{}h ago", seconds / 3_600),
        86_400..=604_799 => format!("{}d ago", seconds / 86_400),
        604_800..=2_592_000 => format!("{}w ago", seconds / 604_800),
        2_592_001..=31_535_999 => format!("{}mo ago", seconds / 2_592_000),
        _ => format!("{}y ago", seconds / 31_536_000),
    };
    Some(text)
}

/// Format a `SystemTime` as UTC RFC 3339 without fractional seconds.
pub fn format_rfc3339(time: SystemTime) -> Option<String> {
    let seconds = time.duration_since(UNIX_EPOCH).ok()?.as_secs();
    let days = (seconds / 86_400) as i64;
    let rem = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3_600,
        (rem % 3_600) / 60,
        rem % 60
    ))
}

/// Days since 1970-01-01 for a proleptic Gregorian date.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month = i64::from(month);
    let day = i64::from(day);
    let day_of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// Inverse of [`days_from_civil`].
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };
    let year = if month <= 2 { year + 1 } else { year };
    (year, month as u32, day as u32)
}

fn parse_day(text: &str) -> Option<SystemTime> {
    let bytes = text.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year: i64 = text.get(0..4)?.parse().ok()?;
    let month: u32 = text.get(5..7)?.parse().ok()?;
    let day: u32 = text.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    if days < 0 {
        return None;
    }
    UNIX_EPOCH.checked_add(Duration::from_secs(days as u64 * 86_400))
}

/// Parse a date filter used by `ci runs --created` and `cache list --created`.
///
/// Accepted forms: `YYYY-MM-DD` (the whole UTC day), an RFC 3339 timestamp
/// (exact second), optionally prefixed with `>=`, `>`, `<=` or `<`.
/// Returns inclusive lower bound and exclusive upper bound.
pub fn parse_date_filter(raw: &str) -> Result<(Option<SystemTime>, Option<SystemTime>), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("date filter must not be empty".into());
    }
    let (operator, rest) = if let Some(rest) = trimmed.strip_prefix(">=") {
        (">=", rest.trim())
    } else if let Some(rest) = trimmed.strip_prefix("<=") {
        ("<=", rest.trim())
    } else if let Some(rest) = trimmed.strip_prefix('>') {
        (">", rest.trim())
    } else if let Some(rest) = trimmed.strip_prefix('<') {
        ("<", rest.trim())
    } else {
        ("", trimmed)
    };
    let (start, next) = if let Some(day) = parse_day(rest) {
        let next = day
            .checked_add(Duration::from_secs(86_400))
            .ok_or_else(|| "date is out of range".to_string())?;
        (day, next)
    } else if let Some(instant) = parse_rfc3339(rest) {
        let next = instant
            .checked_add(Duration::from_secs(1))
            .ok_or_else(|| "date is out of range".to_string())?;
        (instant, next)
    } else {
        return Err(format!(
            "invalid date '{raw}': use YYYY-MM-DD or an RFC 3339 timestamp, optionally prefixed with >=, >, <= or <"
        ));
    };
    Ok(match operator {
        "" => (Some(start), Some(next)),
        ">=" => (Some(start), None),
        ">" => (Some(next), None),
        "<=" => (None, Some(next)),
        "<" => (None, Some(start)),
        _ => unreachable!(),
    })
}

/// Whether an RFC 3339 timestamp falls inside `[after, before)`.
pub fn in_range(iso: &str, after: Option<SystemTime>, before: Option<SystemTime>) -> Option<bool> {
    let instant = parse_rfc3339(iso)?;
    if after.is_some_and(|bound| instant < bound) {
        return Some(false);
    }
    if before.is_some_and(|bound| instant >= bound) {
        return Some(false);
    }
    Some(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_zulu_and_offsets() {
        let zulu = parse_rfc3339("2026-11-03T10:00:00Z").unwrap();
        let offset = parse_rfc3339("2026-11-03T18:00:00+08:00").unwrap();
        assert_eq!(zulu, offset);

        // Server pipeline rows serialize NaiveDateTime with a space and
        // optional fractional seconds; treat the value as UTC.
        let naive = parse_rfc3339("2026-11-03 10:00:00.123456").unwrap();
        assert_eq!(naive, parse_rfc3339("2026-11-03T10:00:00.123456Z").unwrap());
        let fractional = parse_rfc3339("2026-11-03T10:00:00.123456Z").unwrap();
        let whole = parse_rfc3339("2026-11-03T10:00:00Z").unwrap();
        assert_eq!(
            fractional.duration_since(whole).unwrap(),
            Duration::from_micros(123456)
        );
        assert_eq!(
            parse_rfc3339("2026-11-03T18:00:00.1234560+08:00"),
            Some(fractional)
        );
        assert!(parse_rfc3339("2026-11-03T18:00:00+25:00").is_none());

        assert!(parse_rfc3339("not a date").is_none());
        assert!(parse_rfc3339("2026-13-40T99:00:00Z").is_none());
    }

    #[test]
    fn renders_relative_ages() {
        // A timestamp in the past by a known delta, built from now().
        let now = SystemTime::now();
        let two_hours_ago = now - Duration::from_secs(2 * 3_600 + 30);
        let seconds = two_hours_ago.duration_since(UNIX_EPOCH).unwrap().as_secs();
        let iso = format_iso(seconds);
        assert_eq!(relative(&iso).as_deref(), Some("2h ago"));
    }

    /// Minimal reverse formatting for tests (UTC, no fractional part).
    fn format_iso(seconds: u64) -> String {
        let days = (seconds / 86_400) as i64;
        let rem = seconds % 86_400;
        let (year, month, day) = civil_from_days(days);
        format!(
            "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
            rem / 3_600,
            (rem % 3_600) / 60,
            rem % 60
        )
    }
}
