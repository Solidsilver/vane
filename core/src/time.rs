//! Pure-Rust calendar, ISO-8601 parsing, and local-offset formatting.
use std::cell::Cell;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CivilDateTime {
    pub year: i32,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    /// 0 = Sunday, 1 = Monday, ..., 6 = Saturday
    pub weekday: u8,
}

/// Convert days since 1970-01-01 to (year, month, day) using Hinnant's algorithm.
pub fn civil_from_days(z: i64) -> (i32, u8, u8) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + i64::from(m <= 2);
    (y as i32, m as u8, d as u8)
}

/// Convert (year, month, day) to days since 1970-01-01.
pub fn days_from_civil(year: i32, month: u8, day: u8) -> i64 {
    let y = i64::from(year) - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

pub fn to_local(ts: i64, utc_offset_sec: i32) -> CivilDateTime {
    let local = ts + i64::from(utc_offset_sec);
    let days = local.div_euclid(86_400);
    let secs = local.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = (secs / 3600) as u8;
    let minute = ((secs % 3600) / 60) as u8;
    let second = (secs % 60) as u8;
    let weekday = (days + 4).rem_euclid(7) as u8;
    CivilDateTime {
        year,
        month,
        day,
        hour,
        minute,
        second,
        weekday,
    }
}

pub fn local_day_index(ts: i64, utc_offset_sec: i32) -> i64 {
    (ts + i64::from(utc_offset_sec)).div_euclid(86_400)
}

/// Parse ISO-8601 timestamp (`YYYY-MM-DDTHH:MM[:SS][.fff][Z|+HH:MM|-HH:MM]`).
pub fn parse_iso8601(s: &str, default_offset_sec: i32) -> Option<i64> {
    let s = s.trim();
    if s.len() < 16 {
        return None;
    }
    let year: i32 = s.get(0..4)?.parse().ok()?;
    let month: u8 = s.get(5..7)?.parse().ok()?;
    let day: u8 = s.get(8..10)?.parse().ok()?;
    let hour: u8 = s.get(11..13)?.parse().ok()?;
    let minute: u8 = s.get(14..16)?.parse().ok()?;

    let mut rest = s.get(16..)?;
    let mut second: u8 = 0;
    if let Some(after_colon) = rest.strip_prefix(':') {
        second = after_colon.get(0..2)?.parse().ok()?;
        rest = after_colon.get(2..)?;
    }
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits = after_dot.bytes().take_while(|b| b.is_ascii_digit()).count();
        rest = after_dot.get(digits..)?;
    }

    let offset_sec = if rest.is_empty() {
        default_offset_sec
    } else if rest == "Z" || rest == "z" {
        0
    } else if rest.len() >= 6 && (rest.starts_with('+') || rest.starts_with('-')) {
        let sign = if rest.starts_with('-') { -1 } else { 1 };
        let oh: i32 = rest.get(1..3)?.parse().ok()?;
        let om: i32 = rest.get(4..6)?.parse().ok()?;
        sign * (oh * 3600 + om * 60)
    } else {
        default_offset_sec
    };

    let days = days_from_civil(year, month, day);
    let local_sec = days * 86_400 + i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second);
    Some(local_sec - i64::from(offset_sec))
}

pub fn weekday_short(weekday: u8) -> &'static str {
    match weekday % 7 {
        0 => "Sun",
        1 => "Mon",
        2 => "Tue",
        3 => "Wed",
        4 => "Thu",
        5 => "Fri",
        _ => "Sat",
    }
}

thread_local! {
    /// Times are only put into words on the main thread, so this stays there.
    static TWELVE_HOUR: Cell<bool> = const { Cell::new(false) };
}

/// Shows times on this thread as `3:10pm` rather than `15:10`.
pub fn set_twelve_hour(on: bool) {
    TWELVE_HOUR.set(on);
}

/// `15:10` or `3:10pm`. A whole hour is `15:00` or `3pm`.
pub fn format_clock(ts: i64, utc_offset_sec: i32) -> String {
    let dt = to_local(ts, utc_offset_sec);
    if !TWELVE_HOUR.get() {
        return format!("{:02}:{:02}", dt.hour, dt.minute);
    }
    let half = if dt.hour < 12 { "am" } else { "pm" };
    match (dt.hour % 12, dt.minute) {
        (0, 0) => format!("12{half}"),
        (h, 0) => format!("{h}{half}"),
        (0, m) => format!("12:{m:02}{half}"),
        (h, m) => format!("{h}:{m:02}{half}"),
    }
}

pub fn format_day_short(ts: i64, utc_offset_sec: i32) -> String {
    let dt = to_local(ts, utc_offset_sec);
    format!("{} {}", weekday_short(dt.weekday), dt.day)
}

pub fn format_day_clock(ts: i64, utc_offset_sec: i32) -> String {
    let dt = to_local(ts, utc_offset_sec);
    format!(
        "{} {}, {}",
        weekday_short(dt.weekday),
        dt.day,
        format_clock(ts, utc_offset_sec)
    )
}

pub fn part_of_day(hour: u8) -> &'static str {
    match hour {
        0..=4 => "overnight",
        5..=11 => "morning",
        12..=16 => "afternoon",
        17..=20 => "evening",
        _ => "night",
    }
}

/// Honest timestamp label: real clock for Now, exact time within 72 h, part-of-day past day 3.
pub fn honest_time_label(ts: i64, now_ts: i64, utc_offset_sec: i32, is_now: bool) -> String {
    if is_now {
        return format!("Now, {}", format_clock(now_ts, utc_offset_sec));
    }

    let dt = to_local(ts, utc_offset_sec);
    let now_day = local_day_index(now_ts, utc_offset_sec);
    let day_diff = local_day_index(ts, utc_offset_sec) - now_day;

    if day_diff < 0 {
        format_day_clock(ts, utc_offset_sec)
    } else if day_diff == 0 {
        format!("Today, {}", format_clock(ts, utc_offset_sec))
    } else if day_diff == 1 {
        format!("Tomorrow, {}", format_clock(ts, utc_offset_sec))
    } else if day_diff <= 3 {
        format_day_clock(ts, utc_offset_sec)
    } else {
        format!(
            "{} {}, {}",
            weekday_short(dt.weekday),
            dt.day,
            part_of_day(dt.hour)
        )
    }
}

pub fn format_alert_window(onset: i64, ends: Option<i64>, utc_offset_sec: i32) -> String {
    let start_day = local_day_index(onset, utc_offset_sec);
    match ends {
        None => format!(
            "From {} until further notice",
            format_day_clock(onset, utc_offset_sec)
        ),
        Some(end_ts) => {
            let end_day = local_day_index(end_ts, utc_offset_sec);
            if start_day == end_day {
                format!(
                    "{}, {} to {}",
                    format_day_short(onset, utc_offset_sec),
                    format_clock(onset, utc_offset_sec),
                    format_clock(end_ts, utc_offset_sec)
                )
            } else {
                format!(
                    "{} to {}",
                    format_day_clock(onset, utc_offset_sec),
                    format_day_clock(end_ts, utc_offset_sec)
                )
            }
        }
    }
}

pub fn format_age(fetched_at: i64, now_ts: i64) -> String {
    let diff = (now_ts - fetched_at).max(0);
    if diff < 90 {
        "just now".into()
    } else if diff < 3600 {
        format!("{}m ago", diff / 60)
    } else if diff < 86_400 {
        format!("{}h ago", diff / 3600)
    } else {
        format!("{}d ago", diff / 86_400)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_epoch_and_spokane() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        let ts = parse_iso8601("2026-12-26T14:30:00-08:00", 0).unwrap();
        let dt = to_local(ts, -8 * 3600);
        assert_eq!(
            (dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.weekday),
            (2026, 12, 26, 14, 30, 6)
        );
    }

    #[test]
    fn twelve_hour_clock_turns_over_at_noon_and_midnight() {
        let day = 20_000 * 86_400;
        let times = |on| {
            set_twelve_hour(on);
            [0, 5, 9 * 60, 12 * 60, 12 * 60 + 30, 15 * 60 + 5, 23 * 60 + 59]
                .map(|min| format_clock(day + min * 60, 0))
        };
        let twelve = ["12am", "12:05am", "9am", "12pm", "12:30pm", "3:05pm", "11:59pm"];
        assert_eq!(times(true), twelve);
        assert!(honest_time_label(day, day + 15 * 3600, 0, true).ends_with(", 3pm"));
        let full = ["00:00", "00:05", "09:00", "12:00", "12:30", "15:05", "23:59"];
        assert_eq!(times(false), full);
    }

    #[test]
    fn honest_time_shows_real_clock_for_now_and_degrades_after_day_three() {
        let now = parse_iso8601("2026-12-26T14:10:00-08:00", 0).unwrap();
        let slot0 = parse_iso8601("2026-12-26T14:00:00-08:00", 0).unwrap();
        let day2 = parse_iso8601("2026-12-28T15:00:00-08:00", 0).unwrap();
        let day5 = parse_iso8601("2026-12-31T15:00:00-08:00", 0).unwrap();
        assert_eq!(honest_time_label(slot0, now, -8 * 3600, true), "Now, 14:10");
        assert_eq!(honest_time_label(day2, now, -8 * 3600, false), "Mon 28, 15:00");
        assert_eq!(
            honest_time_label(day5, now, -8 * 3600, false),
            "Thu 31, afternoon"
        );
    }
}
