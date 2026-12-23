//! ISO 8601 dates as the code hosts send them, as Unix milliseconds.

const MS_PER_DAY: i64 = 86_400_000;

/// `text` in Unix milliseconds: with or without fractional seconds (Azure
/// DevOps sends seven digits), `Z` or an offset. `None` for anything else.
pub(crate) fn parse_ms(text: Option<&str>) -> Option<i64> {
    let text = text?.trim();
    let bytes = text.as_bytes();
    let number = |from: usize, len: usize| -> Option<i64> {
        let digits = bytes.get(from..from + len)?;
        digits.iter().try_fold(0i64, |value, digit| {
            digit
                .is_ascii_digit()
                .then(|| value * 10 + i64::from(digit - b'0'))
        })
    };
    let is = |at: usize, expected: &[u8]| bytes.get(at).is_some_and(|b| expected.contains(b));
    if !(is(4, b"-") && is(7, b"-") && is(10, b"Tt ") && is(13, b":") && is(16, b":")) {
        return None;
    }
    let (year, month, day) = (number(0, 4)?, number(5, 2)?, number(8, 2)?);
    let (hour, minute, second) = (number(11, 2)?, number(14, 2)?, number(17, 2)?);
    // 60: a leap second.
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }

    let mut at = 19;
    let mut millis = 0;
    if is(at, b".,") {
        at += 1;
        let start = at;
        while bytes.get(at).is_some_and(u8::is_ascii_digit) {
            at += 1;
        }
        let digits = bytes.get(start..at)?;
        for place in 0..3 {
            millis = millis * 10 + digits.get(place).map_or(0, |d| i64::from(d - b'0'));
        }
    }
    let offset_minutes = match bytes.get(at)? {
        b'Z' | b'z' if bytes.len() == at + 1 => 0,
        sign @ (b'+' | b'-') => {
            let hours = number(at + 1, 2)?;
            let minutes_at = if is(at + 3, b":") { at + 4 } else { at + 3 };
            let minutes = number(minutes_at, 2)?;
            if bytes.len() != minutes_at + 2 {
                return None;
            }
            let total = hours * 60 + minutes;
            if *sign == b'-' {
                -total
            } else {
                total
            }
        }
        _ => return None,
    };
    let seconds = hour * 3_600 + (minute - offset_minutes) * 60 + second;
    Some(days_from_civil(year, month, day) * MS_PER_DAY + seconds * 1_000 + millis)
}

/// `ms` as `2026-12-01T10:00:00Z` (whole seconds).
pub(crate) fn to_iso8601(ms: i64) -> String {
    let days = ms.div_euclid(MS_PER_DAY);
    let seconds = ms.rem_euclid(MS_PER_DAY) / 1_000;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        seconds / 3_600,
        seconds / 60 % 60,
        seconds % 60
    )
}

/// Days from 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's
/// algorithm).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-12-01T10:00:00Z.
    const DECEMBER_FIRST: i64 = 1_796_119_200_000;

    #[test]
    fn dates_with_and_without_fractions_parse() {
        for (text, expected) in [
            ("2026-12-01T10:00:00Z", DECEMBER_FIRST),
            ("2026-12-01T10:00:00.123Z", DECEMBER_FIRST + 123),
            ("2026-12-01T10:00:00.1234567Z", DECEMBER_FIRST + 123),
            ("2026-12-01T10:00:00.5Z", DECEMBER_FIRST + 500),
            ("2026-12-01T11:00:00.000+01:00", DECEMBER_FIRST),
            ("2026-12-01T07:00:00-0300", DECEMBER_FIRST),
            (" 2026-12-01T10:00:00Z ", DECEMBER_FIRST),
            ("1970-01-01T00:00:00Z", 0),
            ("1969-12-31T23:59:59Z", -1_000),
            ("2024-02-29T00:00:00Z", 1_709_164_800_000),
        ] {
            assert_eq!(parse_ms(Some(text)), Some(expected), "{text}");
        }
    }

    #[test]
    fn anything_else_is_no_date() {
        for text in [
            "",
            "yesterday",
            "2026-12-01",
            "2026-13-01T10:00:00Z",
            "2026-12-01T10:00:00",
            "2026-12-01T10:00:00Zjunk",
            "2026-12-01T10:00:00+01",
            "2026-12-01T10:00:0é",
        ] {
            assert_eq!(parse_ms(Some(text)), None, "{text}");
        }
        assert_eq!(parse_ms(None), None);
    }

    #[test]
    fn dates_round_trip() {
        for ms in [0, DECEMBER_FIRST, 951_782_400_000, 4_102_444_799_000] {
            assert_eq!(parse_ms(Some(&to_iso8601(ms))), Some(ms));
        }
        assert_eq!(to_iso8601(DECEMBER_FIRST + 999), "2026-12-01T10:00:00Z");
    }
}
