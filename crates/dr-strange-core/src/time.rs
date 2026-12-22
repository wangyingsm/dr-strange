//! Calendar arithmetic without a date-time dependency: RFC-3339 instants and
//! calendar days as unix-epoch milliseconds.

const MS_PER_DAY: i64 = 86_400_000;

/// Days from 1970-01-01 to a proleptic Gregorian date (Hinnant's days-from-civil).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The number the ASCII digits of `s` at `r` spell, or `None` if any is not a
/// digit (a sign included).
fn digits(s: &str, r: std::ops::Range<usize>) -> Option<i64> {
    let field = s.get(r)?;
    if field.is_empty() || !field.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    field.parse().ok()
}

/// How many days `month` of `year` has in the proleptic Gregorian calendar.
fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// The `YYYY-MM-DD` date at the head of `s`, validated, or `None`.
fn civil_date(s: &str) -> Option<(i64, i64, i64)> {
    let b = s.as_bytes();
    if b.len() < 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let (year, month, day) = (digits(s, 0..4)?, digits(s, 5..7)?, digits(s, 8..10)?);
    ((1..=12).contains(&month) && (1..=days_in_month(year, month)).contains(&day))
        .then_some((year, month, day))
}

/// Unix-epoch milliseconds of an RFC-3339 instant
/// (`YYYY-MM-DDTHH:MM:SS[.fff][Z|±HH:MM]`), or `None` if `s` is not one.
pub fn rfc3339_to_epoch_ms(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 20 || (b[10] != b'T' && b[10] != b't' && b[10] != b' ') {
        return None;
    }
    let (year, month, day) = civil_date(s)?;
    let num = |r: std::ops::Range<usize>| digits(s, r);
    let (hour, min, sec) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if b[13] != b':' || b[16] != b':' || hour > 23 || min > 59 || sec > 60 {
        return None;
    }
    let mut rest = &s[19..];
    let mut millis = 0i64;
    if let Some(frac) = rest.strip_prefix('.') {
        let digits: String = frac.chars().take_while(char::is_ascii_digit).collect();
        if digits.is_empty() {
            return None;
        }
        let ms: String = digits.chars().chain("000".chars()).take(3).collect();
        millis = ms.parse::<i64>().ok()?;
        rest = &rest[1 + digits.len()..];
    }
    let offset_min = match rest.as_bytes().first() {
        Some(b'Z') | Some(b'z') if rest.len() == 1 => 0,
        Some(sign @ (b'+' | b'-')) if rest.len() == 6 && rest.as_bytes()[3] == b':' => {
            let h = digits(rest, 1..3)?;
            let m = digits(rest, 4..6)?;
            if h > 23 || m > 59 {
                return None;
            }
            if *sign == b'-' {
                -(h * 60 + m)
            } else {
                h * 60 + m
            }
        }
        _ => return None,
    };
    let days = days_from_civil(year, month, day);
    Some(((days * 86_400 + hour * 3600 + min * 60 + sec - offset_min * 60) * 1000) + millis)
}

/// The proleptic Gregorian date of days since 1970-01-01 (Hinnant's civil-from-days).
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// The RFC-3339 instant in UTC, to the second, of unix-epoch milliseconds.
///
/// The inverse of [`rfc3339_to_epoch_ms`] for whole seconds, so a timestamp this
/// writes can be read back by the `AS OF` clause and by `history`.
pub fn epoch_ms_to_rfc3339(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let (year, month, day) = civil_from_days(secs.div_euclid(86_400));
    let since_midnight = secs.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        since_midnight / 3600,
        (since_midnight % 3600) / 60,
        since_midnight % 60
    )
}

/// The last millisecond of a `YYYY-MM-DD` day in UTC, or `None` if `s` is not one.
pub fn date_end_of_day(s: &str) -> Option<i64> {
    if s.len() != 10 {
        return None;
    }
    let (year, month, day) = civil_date(s)?;
    Some((days_from_civil(year, month, day) + 1) * MS_PER_DAY - 1)
}

#[cfg(test)]
mod lean_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_rfc3339_instant_is_epoch_milliseconds() {
        assert_eq!(rfc3339_to_epoch_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            rfc3339_to_epoch_ms("2026-07-01T00:00:00Z"),
            Some(1_782_864_000_000)
        );
        assert_eq!(
            rfc3339_to_epoch_ms("1970-01-01T01:30:00.250+01:30"),
            Some(250)
        );
        assert_eq!(rfc3339_to_epoch_ms("1969-12-31T23:59:59Z"), Some(-1000));
    }

    #[test]
    fn a_malformed_instant_is_none() {
        for bad in [
            "2026-07-01",
            "2026-07-01T00:00:00",
            "2026-13-01T00:00:00Z",
            "2026-07-01X00:00:00Z",
            "2026-07-01T24:00:00Z",
            "2026-07-01T00:00:00.Z",
            "2026-07-01T00:00:00+0100",
            "2024-02-30T00:00:00Z",
            "2023-02-29T00:00:00Z",
            "2026-04-31T00:00:00Z",
            "+202-07-01T00:00:00Z",
            "-202-07-01T00:00:00Z",
            "2026-07-01T+1:00:00Z",
            "2026-07-01T00:-1:00Z",
            "2026-07-01T00:00:00+-1:00",
        ] {
            assert_eq!(rfc3339_to_epoch_ms(bad), None, "{bad}");
        }
    }

    #[test]
    fn an_instant_written_back_reads_the_same() {
        for s in [
            "1970-01-01T00:00:00Z",
            "2026-11-17T08:20:59Z",
            "2024-02-29T23:59:59Z",
            "2000-02-29T00:00:00Z",
            "2000-03-01T00:00:00Z",
            "1969-12-31T23:59:59Z",
            "1900-01-01T12:00:00Z",
        ] {
            let ms = rfc3339_to_epoch_ms(s).unwrap();
            assert_eq!(epoch_ms_to_rfc3339(ms), s, "{s}");
        }
    }

    #[test]
    fn sub_second_milliseconds_round_down_to_the_second() {
        assert_eq!(epoch_ms_to_rfc3339(1_999), "1970-01-01T00:00:01Z");
        assert_eq!(epoch_ms_to_rfc3339(-1), "1969-12-31T23:59:59Z");
    }

    #[test]
    fn a_day_ends_at_its_last_millisecond_in_utc() {
        assert_eq!(date_end_of_day("1970-01-01"), Some(MS_PER_DAY - 1));
        assert_eq!(
            date_end_of_day("2026-07-01"),
            Some(1_782_864_000_000 + MS_PER_DAY - 1)
        );
        assert_eq!(
            date_end_of_day("2024-02-29"),
            rfc3339_to_epoch_ms("2024-02-29T23:59:59.999Z")
        );
    }

    #[test]
    fn a_malformed_day_is_none() {
        for bad in [
            "2026-7-01",
            "2026-07-1",
            "2026-00-10",
            "2026-07-01T00:00:00Z",
            "abcd-ef-gh",
            "2024-02-31",
            "2100-02-29",
            "2026-06-31",
            "+202-07-01",
            "2026-+7-01",
        ] {
            assert_eq!(date_end_of_day(bad), None, "{bad}");
        }
    }
}
