use std::fmt;

/// A UTC instant with millisecond precision, between the years 0 and 9999
/// (the range RFC 3339 can write).
///
/// ```
/// use steelhook::Timestamp;
///
/// let t = Timestamp::parse_rfc3339("2026-12-09T12:51:37.250+01:00").unwrap();
/// assert_eq!(t.as_millis(), 1_796_817_097_250);
/// assert_eq!(t.to_string(), "2026-12-09T11:51:37.250Z");
/// assert_eq!(Timestamp::from_millis(t.as_millis()), Some(t));
/// ```
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(i64);

/// Days from 1970-01-01 to 0000-01-01 and to 10000-01-01.
const MIN_DAYS: i64 = -719_528;
const END_DAYS: i64 = 2_932_897;
const MS_PER_DAY: i64 = 86_400_000;

impl Timestamp {
    /// The earliest instant, `0000-01-01T00:00:00.000Z`.
    pub const MIN: Timestamp = Timestamp(MIN_DAYS * MS_PER_DAY);
    /// The latest instant, `9999-12-31T23:59:59.999Z`.
    pub const MAX: Timestamp = Timestamp(END_DAYS * MS_PER_DAY - 1);

    /// The instant `millis` milliseconds after the Unix epoch; `None` outside
    /// [`Timestamp::MIN`] to [`Timestamp::MAX`].
    pub fn from_millis(millis: i64) -> Option<Self> {
        (Self::MIN.0..=Self::MAX.0).contains(&millis).then_some(Self(millis))
    }

    /// Milliseconds since the Unix epoch (negative before 1970).
    pub fn as_millis(self) -> i64 {
        self.0
    }

    /// Parses an RFC 3339 date-time such as `2026-12-09T11:51:37Z` or
    /// `2026-12-09 12:51:37.5+01:00`. Fractional seconds past milliseconds
    /// are cut off; a leap second (`:60`) counts as the next second.
    pub fn parse_rfc3339(s: &str) -> Option<Self> {
        let b = s.as_bytes();
        if b.len() < 20 {
            return None;
        }
        let num = |range: std::ops::Range<usize>| -> Option<i64> {
            let digits = b.get(range)?;
            digits.iter().try_fold(0_i64, |n, d| d.is_ascii_digit().then(|| n * 10 + i64::from(d - b'0')))
        };
        let (year, month, day) = (num(0..4)?, num(5..7)?, num(8..10)?);
        let (hour, minute, second) = (num(11..13)?, num(14..16)?, num(17..19)?);
        if b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b't' | b' ') || b[13] != b':' || b[16] != b':' {
            return None;
        }
        if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) {
            return None;
        }
        if hour > 23 || minute > 59 || second > 60 {
            return None;
        }
        let mut rest = &s[19..];
        let mut millis = 0;
        if let Some(fraction) = rest.strip_prefix('.') {
            let digits = fraction.bytes().take_while(u8::is_ascii_digit).count();
            if digits == 0 {
                return None;
            }
            for (i, d) in fraction.bytes().take(3).take_while(u8::is_ascii_digit).enumerate() {
                millis += i64::from(d - b'0') * [100, 10, 1][i];
            }
            rest = &fraction[digits..];
        }
        let offset_minutes = match rest {
            "Z" | "z" => 0,
            _ => {
                let (negative, hhmm) = match rest.strip_prefix('+') {
                    Some(r) => (false, r),
                    None => (true, rest.strip_prefix('-').or_else(|| rest.strip_prefix('\u{2212}'))?),
                };
                let o = hhmm.as_bytes();
                if o.len() != 5 || o[2] != b':' || !o.iter().enumerate().all(|(i, c)| i == 2 || c.is_ascii_digit()) {
                    return None;
                }
                let (h, m) = (i64::from((o[0] - b'0') * 10 + o[1] - b'0'), i64::from((o[3] - b'0') * 10 + o[4] - b'0'));
                if h > 23 || m > 59 {
                    return None;
                }
                if negative { -(h * 60 + m) } else { h * 60 + m }
            }
        };
        let days = days_from_civil(year, month, day);
        let seconds = hour * 3600 + minute * 60 + second - offset_minutes * 60;
        Self::from_millis(days * MS_PER_DAY + seconds * 1000 + millis)
    }

    /// RFC 3339 in UTC with milliseconds, such as `2026-12-09T11:51:37.000Z`.
    pub fn to_rfc3339(self) -> String {
        self.to_string()
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let days = self.0.div_euclid(MS_PER_DAY);
        let ms = self.0.rem_euclid(MS_PER_DAY);
        let (year, month, day) = civil_from_days(days);
        let (h, m, s, ms) = (ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000);
        write!(f, "{year:04}-{month:02}-{day:02}T{h:02}:{m:02}:{s:02}.{ms:03}Z")
    }
}

impl fmt::Debug for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Timestamp({self})")
    }
}

fn is_leap(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if is_leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's
/// `days_from_civil`).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The inverse of [`days_from_civil`].
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(s: &str) -> Option<i64> {
        Timestamp::parse_rfc3339(s).map(Timestamp::as_millis)
    }

    #[test]
    fn parses_rfc3339() {
        let cases = [
            ("1970-01-01T00:00:00Z", 0),
            ("2026-12-09T11:51:37Z", 1_796_817_097_000),
            ("2026-12-09t11:51:37z", 1_796_817_097_000),
            ("2026-12-09 11:51:37Z", 1_796_817_097_000),
            ("2026-12-09T12:51:37+01:00", 1_796_817_097_000),
            ("2026-12-09T06:21:37-05:30", 1_796_817_097_000),
            ("2026-12-09T06:21:37\u{2212}05:30", 1_796_817_097_000),
            ("2026-12-10T11:50:37+23:59", 1_796_817_097_000),
            ("2026-12-09T11:51:37.5Z", 1_796_817_097_500),
            ("2026-12-09T11:51:37.123456789123Z", 1_796_817_097_123),
            ("2026-12-09T11:51:37.0009Z", 1_796_817_097_000),
            ("1969-12-31T23:59:59.999Z", -1),
            ("2024-02-29T00:00:00Z", 1_709_164_800_000),
            ("2000-02-29T00:00:00Z", 951_782_400_000),
            ("2016-12-31T23:59:60Z", 1_483_228_800_000),
            ("0000-01-01T00:00:00Z", Timestamp::MIN.0),
            ("9999-12-31T23:59:59.999Z", Timestamp::MAX.0),
        ];
        for (raw, expected) in cases {
            assert_eq!(ms(raw), Some(expected), "{raw}");
        }
    }

    #[test]
    fn refuses_invalid_dates() {
        for raw in [
            "",
            "2026-12-09",
            "2026-12-09T11:51:37",
            "2026-12-09T11:51Z",
            "2023-02-29T00:00:00Z",
            "1900-02-29T00:00:00Z",
            "2026-04-31T00:00:00Z",
            "2026-13-01T00:00:00Z",
            "2026-00-01T00:00:00Z",
            "2026-12-00T00:00:00Z",
            "2026-12-09T24:00:00Z",
            "2026-12-09T11:60:00Z",
            "2026-12-09T11:51:61Z",
            "2026-12-09T11:51:37.Z",
            "2026-12-09T11:51:37+0100",
            "2026-12-09T11:51:37+24:00",
            "2026-12-09T11:51:37+01:60",
            "2026-12-09T11:51:37+1:00",
            "2026-12-09T11:51:37Zjunk",
            "2026-12-09X11:51:37Z",
            "+2026-12-09T11:51:37Z",
            "２026-12-09T11:51:37Z",
            "0000-01-01T00:00:00+00:01",
            "9999-12-31T23:59:59-00:01",
        ] {
            assert_eq!(ms(raw), None, "{raw}");
        }
    }

    #[test]
    fn millis_round_trip_and_range() {
        for millis in [0, -1, 1, 1_796_817_097_123, -62_135_596_800_000, Timestamp::MIN.0, Timestamp::MAX.0] {
            let t = Timestamp::from_millis(millis).unwrap();
            assert_eq!(Timestamp::parse_rfc3339(&t.to_string()), Some(t), "{t}");
        }
        assert_eq!(Timestamp::from_millis(Timestamp::MIN.0 - 1), None);
        assert_eq!(Timestamp::from_millis(Timestamp::MAX.0 + 1), None);
        assert_eq!(Timestamp::from_millis(i64::MAX), None);
        assert_eq!(Timestamp::MIN.to_string(), "0000-01-01T00:00:00.000Z");
        assert_eq!(Timestamp::MAX.to_string(), "9999-12-31T23:59:59.999Z");
        assert_eq!(Timestamp::from_millis(-1).unwrap().to_string(), "1969-12-31T23:59:59.999Z");
        assert_eq!(Timestamp::from_millis(951_782_400_000).unwrap().to_rfc3339(), "2000-02-29T00:00:00.000Z");
    }

    #[test]
    fn every_day_round_trips() {
        // Each day of a few centuries, against a plain day-by-day count.
        let (mut y, mut m, mut d) = (1599, 1, 1);
        let mut days = days_from_civil(1599, 1, 1);
        while y < 2401 {
            assert_eq!(civil_from_days(days), (y, m, d));
            assert_eq!(days_from_civil(y, m, d), days);
            d += 1;
            if d > days_in_month(y, m) {
                (d, m) = (1, m + 1);
                if m > 12 {
                    (m, y) = (1, y + 1);
                }
            }
            days += 1;
        }
    }
}
