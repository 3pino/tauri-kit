//! Local ISO 8601 timestamps with millisecond precision and UTC offset.

use std::time::{SystemTime, UNIX_EPOCH};

/// Fixed length of a log timestamp (`YYYY-MM-DDTHH:mm:ss.SSS+HH:MM`).
pub const LOG_TIMESTAMP_LEN: usize = 29;

/// A broken-down local date/time with its UTC offset in minutes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalDateTime {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    pub millis: u32,
    pub offset_minutes: i32,
}

impl LocalDateTime {
    /// Returns the current local date/time.
    pub fn now() -> Self {
        platform::now()
    }

    /// Formats as `YYYY-MM-DDTHH:mm:ss.SSS+HH:MM` (used for log lines).
    pub fn format_log(&self) -> String {
        let (sign, abs_min) = offset_sign_and_abs(self.offset_minutes);
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}{sign}{:02}:{:02}",
            self.year,
            self.month,
            self.day,
            self.hour,
            self.minute,
            self.second,
            self.millis,
            abs_min / 60,
            abs_min % 60
        )
    }

    /// Formats as `YYYY-MM-DDTHH:mm:ss+HH:MM` (used for report `created_at`).
    pub fn format_report(&self) -> String {
        let (sign, abs_min) = offset_sign_and_abs(self.offset_minutes);
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{sign}{:02}:{:02}",
            self.year,
            self.month,
            self.day,
            self.hour,
            self.minute,
            self.second,
            abs_min / 60,
            abs_min % 60
        )
    }

    /// Formats as `YYYYMMDD-HHMMSS` (used for exported filenames).
    pub fn format_export_stamp(&self) -> String {
        format!(
            "{:04}{:02}{:02}-{:02}{:02}{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }
}

fn offset_sign_and_abs(offset_minutes: i32) -> (char, i32) {
    if offset_minutes < 0 {
        ('-', offset_minutes.saturating_neg())
    } else {
        ('+', offset_minutes)
    }
}

/// Returns the current local log timestamp (`YYYY-MM-DDTHH:mm:ss.SSS+HH:MM`).
pub fn log_timestamp() -> String {
    LocalDateTime::now().format_log()
}

/// Returns the current local report timestamp (`YYYY-MM-DDTHH:mm:ss+HH:MM`).
pub fn report_timestamp() -> String {
    LocalDateTime::now().format_report()
}

/// Returns the current local export stamp (`YYYYMMDD-HHMMSS`).
pub fn export_stamp() -> String {
    LocalDateTime::now().format_export_stamp()
}

/// Returns the current Unix timestamp in milliseconds.
pub fn unix_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

/// Converts a Gregorian civil date to days since 1970-01-01 (Howard Hinnant's algorithm).
#[cfg_attr(unix, allow(dead_code))]
fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let y = i64::from(year) - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = i64::from(month);
    let d = i64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Converts days since 1970-01-01 to a Gregorian civil date `(year, month, day)`.
#[cfg(not(any(unix, windows)))]
fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (year as i32, m as u32, d as u32)
}

#[cfg(unix)]
mod platform {
    use super::LocalDateTime;
    use std::time::{SystemTime, UNIX_EPOCH};

    pub fn now() -> LocalDateTime {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let secs = now.as_secs() as libc::time_t;
        let millis = now.subsec_millis();
        // Safety: libc::tm is plain C data initialized immediately by localtime_r.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        let ok = unsafe { !libc::localtime_r(&secs, &mut tm).is_null() };
        if !ok {
            return LocalDateTime {
                year: 1970,
                month: 1,
                day: 1,
                hour: 0,
                minute: 0,
                second: 0,
                millis,
                offset_minutes: 0,
            };
        }
        LocalDateTime {
            year: tm.tm_year + 1900,
            month: (tm.tm_mon + 1) as u32,
            day: tm.tm_mday as u32,
            hour: tm.tm_hour as u32,
            minute: tm.tm_min as u32,
            second: tm.tm_sec.clamp(0, 59) as u32,
            millis,
            offset_minutes: (tm.tm_gmtoff / 60) as i32,
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::{days_from_civil, LocalDateTime};

    #[repr(C)]
    struct SystemTimeWin {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }

    extern "system" {
        fn GetLocalTime(system_time: *mut SystemTimeWin);
        fn GetSystemTime(system_time: *mut SystemTimeWin);
    }

    fn zero_st() -> SystemTimeWin {
        SystemTimeWin {
            year: 0,
            month: 0,
            day_of_week: 0,
            day: 0,
            hour: 0,
            minute: 0,
            second: 0,
            milliseconds: 0,
        }
    }

    fn to_epoch_seconds(st: &SystemTimeWin) -> i64 {
        let days = days_from_civil(i32::from(st.year), u32::from(st.month), u32::from(st.day));
        days * 86_400
            + i64::from(st.hour) * 3_600
            + i64::from(st.minute) * 60
            + i64::from(st.second)
    }

    pub fn now() -> LocalDateTime {
        let mut local = zero_st();
        let mut utc = zero_st();
        // Safety: both structs are repr(C) and initialized by Win32.
        unsafe {
            GetLocalTime(&mut local);
            GetSystemTime(&mut utc);
        }
        let diff_secs = to_epoch_seconds(&local) - to_epoch_seconds(&utc);
        // Round to the nearest minute in case the second ticked between the two calls.
        let offset_minutes = if diff_secs >= 0 {
            ((diff_secs + 30) / 60) as i32
        } else {
            ((diff_secs - 30) / 60) as i32
        };
        LocalDateTime {
            year: i32::from(local.year),
            month: u32::from(local.month),
            day: u32::from(local.day),
            hour: u32::from(local.hour),
            minute: u32::from(local.minute),
            second: u32::from(local.second).min(59),
            millis: u32::from(local.milliseconds).min(999),
            offset_minutes,
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod platform {
    use super::{civil_from_days, LocalDateTime};
    use std::time::{SystemTime, UNIX_EPOCH};

    pub fn now() -> LocalDateTime {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let total_secs = now.as_secs() as i64;
        let days = total_secs.div_euclid(86_400);
        let secs_of_day = total_secs.rem_euclid(86_400);
        let (year, month, day) = civil_from_days(days);
        LocalDateTime {
            year,
            month,
            day,
            hour: (secs_of_day / 3_600) as u32,
            minute: ((secs_of_day % 3_600) / 60) as u32,
            second: (secs_of_day % 60) as u32,
            millis: now.subsec_millis(),
            offset_minutes: 0,
        }
    }
}

/// Parses an ISO 8601 timestamp at the start of `s` into `(utc_epoch_ms, consumed_bytes)`.
///
/// Accepts `YYYY-MM-DDTHH:mm:ss.SSS+HH:MM`, `YYYY-MM-DDTHH:mm:ss.SSS-HH:MM`, and `...Z`.
/// Fractional milliseconds are optional.
pub fn parse_timestamp_prefix(s: &str) -> Option<(i64, usize)> {
    let b = s.as_bytes();
    if b.len() < 20 {
        return None;
    }
    let digits = |start: usize, len: usize| -> Option<u32> {
        let slice = b.get(start..start + len)?;
        let mut val = 0u32;
        for &c in slice {
            if !c.is_ascii_digit() {
                return None;
            }
            val = val * 10 + u32::from(c - b'0');
        }
        Some(val)
    };
    let year = digits(0, 4)? as i32;
    if b[4] != b'-' {
        return None;
    }
    let month = digits(5, 2)?;
    if !(1..=12).contains(&month) || b[7] != b'-' {
        return None;
    }
    let day = digits(8, 2)?;
    if !(1..=31).contains(&day) || b[10] != b'T' {
        return None;
    }
    let hour = digits(11, 2)?;
    if hour > 23 || b[13] != b':' {
        return None;
    }
    let minute = digits(14, 2)?;
    if minute > 59 || b[16] != b':' {
        return None;
    }
    let second = digits(17, 2)?;
    if second > 59 {
        return None;
    }

    let mut pos = 19;
    let mut millis = 0u32;
    if b.get(pos) == Some(&b'.') {
        pos += 1;
        let frac_start = pos;
        let mut scale = 100u32;
        while let Some(&c) = b.get(pos) {
            if !c.is_ascii_digit() {
                break;
            }
            if scale > 0 {
                millis += u32::from(c - b'0') * scale;
                scale /= 10;
            }
            pos += 1;
        }
        if pos == frac_start {
            return None;
        }
    }

    let (offset_minutes, end) = match b.get(pos)? {
        b'Z' | b'z' => (0i32, pos + 1),
        sign @ (b'+' | b'-') => {
            let oh = digits(pos + 1, 2)?;
            if oh > 23 || b.get(pos + 3) != Some(&b':') {
                return None;
            }
            let om = digits(pos + 4, 2)?;
            if om > 59 {
                return None;
            }
            let total = (oh * 60 + om) as i32;
            (if *sign == b'-' { -total } else { total }, pos + 6)
        }
        _ => return None,
    };

    let days = days_from_civil(year, month, day);
    let local_secs =
        days * 86_400 + i64::from(hour) * 3_600 + i64::from(minute) * 60 + i64::from(second);
    let utc_secs = local_secs - i64::from(offset_minutes) * 60;
    let utc_ms = utc_secs * 1_000 + i64::from(millis);
    Some((utc_ms, end))
}

/// Returns `(utc_epoch_ms, prefix_len)` when `line` starts with a log timestamp followed by `' '`.
pub fn parse_log_line_timestamp(line: &str) -> Option<(i64, usize)> {
    let (epoch_ms, end) = parse_timestamp_prefix(line)?;
    if line.as_bytes().get(end) == Some(&b' ') {
        Some((epoch_ms, end))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_timestamps_consistently() {
        let dt = LocalDateTime {
            year: 2026,
            month: 12,
            day: 25,
            hour: 8,
            minute: 50,
            second: 27,
            millis: 123,
            offset_minutes: 9 * 60,
        };
        assert_eq!(dt.format_log(), "2026-12-25T08:50:27.123+09:00");
        assert_eq!(dt.format_log().len(), LOG_TIMESTAMP_LEN);
        assert_eq!(dt.format_report(), "2026-12-25T08:50:27+09:00");
        assert_eq!(dt.format_export_stamp(), "20261225-085027");

        let neg = LocalDateTime {
            offset_minutes: -5 * 60 - 30,
            ..dt
        };
        assert_eq!(neg.format_log(), "2026-12-25T08:50:27.123-05:30");

        let utc = LocalDateTime {
            offset_minutes: 0,
            ..dt
        };
        assert_eq!(utc.format_log(), "2026-12-25T08:50:27.123+00:00");
    }

    #[test]
    fn parses_and_orders_across_offsets() {
        let (a, len_a) =
            parse_log_line_timestamp("2026-12-25T08:50:27.123+09:00 I [app] hello").unwrap();
        let (b, len_b) =
            parse_log_line_timestamp("2026-12-24T23:50:27.124Z I [app] next").unwrap();
        let (c, _) =
            parse_log_line_timestamp("2026-12-24T18:50:27.122-05:00 I [app] earlier").unwrap();
        assert_eq!(len_a, LOG_TIMESTAMP_LEN);
        assert_eq!(len_b, 24);
        assert_eq!(b - a, 1);
        assert_eq!(a - c, 1);

        assert!(parse_log_line_timestamp("not a timestamp").is_none());
        assert!(parse_log_line_timestamp("2026-12-25T08:50:27.123+09:00").is_none());
        assert!(parse_log_line_timestamp("2026-13-25T08:50:27.123+09:00 I [a] b").is_none());
    }
}
