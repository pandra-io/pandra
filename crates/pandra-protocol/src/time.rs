//! Points in time as records and documents write them: RFC 3339 in UTC with whole seconds, and
//! the wider RFC 3339 that harnesses record and users type.
//!
//! The civil-date arithmetic is our own: it is a few lines, and a date crate would bring time
//! zones and formats Pandra never writes.

use std::fmt;
use std::str::FromStr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use pandra_package::Untrusted;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

/// The seconds in a day; UTC as Pandra writes it has no leap seconds.
const SECONDS_PER_DAY: i64 = 86_400;
/// `0000-01-01T00:00:00Z` in seconds since the Unix epoch, the earliest time with a four-digit
/// year.
const MIN_SECONDS: i64 = -62_167_219_200;
/// `9999-12-31T23:59:59Z` in seconds since the Unix epoch, the latest time with a four-digit year.
const MAX_SECONDS: i64 = 253_402_300_799;
/// The days from `0000-03-01`, where the arithmetic's 400-year eras start, to `1970-01-01`.
const EPOCH_DAYS_FROM_ERA_START: i64 = 719_468;
/// The days in a 400-year era of the Gregorian calendar.
const DAYS_PER_ERA: i64 = 146_097;
/// The length of `2026-11-09T06:12:03Z`.
const TEXT_LEN: usize = 20;
/// The digits of a fraction of a second that a [`SystemTime`] keeps.
const NANOS_DIGITS: usize = 9;

/// A point in time to the second, written as RFC 3339 in UTC, such as `2026-11-09T06:12:03Z`.
///
/// It orders chronologically, and JSON holds it as that text. The years are 0000 to 9999.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Timestamp {
    /// Seconds since the Unix epoch, from [`MIN_SECONDS`] to [`MAX_SECONDS`].
    seconds: i64,
}

impl Timestamp {
    /// Returns `time` without its fraction of a second, rounded down.
    ///
    /// A time outside the years 0000 to 9999 becomes the nearest time inside them, so that its text
    /// can be read back.
    pub fn from_system_time(time: SystemTime) -> Self {
        let seconds = match time.duration_since(UNIX_EPOCH) {
            Ok(after) => i64::try_from(after.as_secs()).unwrap_or(i64::MAX),
            Err(before) => {
                let before = before.duration();
                let whole = i64::try_from(before.as_secs()).unwrap_or(i64::MAX);
                // Rounding down: half a second before the epoch is in the second before it.
                -whole - i64::from(before.subsec_nanos() > 0)
            }
        };
        Self {
            seconds: seconds.clamp(MIN_SECONDS, MAX_SECONDS),
        }
    }

    /// Returns the time as a [`SystemTime`].
    pub fn to_system_time(&self) -> SystemTime {
        let offset = Duration::from_secs(self.seconds.unsigned_abs());
        if self.seconds < 0 {
            UNIX_EPOCH - offset
        } else {
            UNIX_EPOCH + offset
        }
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (year, month, day) = civil_from_days(self.seconds.div_euclid(SECONDS_PER_DAY));
        let second_of_day = self.seconds.rem_euclid(SECONDS_PER_DAY);
        write!(
            f,
            "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
            second_of_day / 3600,
            second_of_day % 3600 / 60,
            second_of_day % 60
        )
    }
}

impl FromStr for Timestamp {
    type Err = TimestampError;

    /// Reads exactly the form [`Display`](fmt::Display) writes: `YYYY-MM-DDTHH:MM:SSZ`, with an
    /// uppercase `T` and `Z`, no fraction, and no other offset.
    fn from_str(s: &str) -> Result<Self, TimestampError> {
        let bytes = s.as_bytes();
        match read_date_time(bytes, |separator| separator == b'T') {
            Some(seconds) if bytes.len() == TEXT_LEN && bytes[TEXT_LEN - 1] == b'Z' => {
                Ok(Self { seconds })
            }
            _ => Err(TimestampError { text: s.to_owned() }),
        }
    }
}

/// Reads an RFC 3339 time: `T` or `t` between the date and the time, an optional fraction of a
/// second of any length, and `Z`, `z`, or an offset `+HH:MM` or `-HH:MM`.
///
/// The fraction is kept to the nanosecond and any further digits are dropped. `None` when `text`
/// is not such a time, or is a leap second or a time outside the years 0000 to 9999 once in UTC.
#[must_use]
pub fn parse_rfc3339(text: &str) -> Option<SystemTime> {
    let bytes = text.as_bytes();
    let local = read_date_time(bytes, |separator| matches!(separator, b'T' | b't'))?;
    let mut rest = &bytes[TEXT_LEN - 1..];
    let mut nanos = 0_u64;
    if let Some(fraction) = rest.strip_prefix(b".") {
        let length = fraction
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        if length == 0 {
            return None;
        }
        nanos = fraction[..length]
            .iter()
            .chain(std::iter::repeat(&b'0'))
            .take(NANOS_DIGITS)
            .fold(0, |value, digit| value * 10 + u64::from(digit - b'0'));
        rest = &fraction[length..];
    }
    let offset = match rest {
        b"Z" | b"z" => 0,
        [sign @ (b'+' | b'-'), h0, h1, b':', m0, m1] => {
            let (Some(hours), Some(minutes)) = (number(&[*h0, *h1]), number(&[*m0, *m1])) else {
                return None;
            };
            if hours >= 24 || minutes >= 60 {
                return None;
            }
            let offset = hours * 3600 + minutes * 60;
            if *sign == b'-' { -offset } else { offset }
        }
        _ => return None,
    };
    let utc = local - offset;
    if !(MIN_SECONDS..=MAX_SECONDS).contains(&utc) {
        return None;
    }
    Some(Timestamp { seconds: utc }.to_system_time() + Duration::from_nanos(nanos))
}

/// Reads the date and time of day that start `bytes`, `YYYY-MM-DD?HH:MM:SS` with a `?` that
/// `separator` accepts, as seconds since the Unix epoch in the calendar's own time.
fn read_date_time(bytes: &[u8], separator: impl Fn(u8) -> bool) -> Option<i64> {
    let bytes = bytes.get(..TEXT_LEN - 1)?;
    let separated = [(4, b'-'), (7, b'-'), (13, b':'), (16, b':')]
        .iter()
        .all(|&(index, expected)| bytes[index] == expected);
    if !separated || !separator(bytes[10]) {
        return None;
    }
    let year = number(&bytes[0..4])?;
    let month = number(&bytes[5..7])?;
    let day = number(&bytes[8..10])?;
    let hour = number(&bytes[11..13])?;
    let minute = number(&bytes[14..16])?;
    let second = number(&bytes[17..19])?;
    let valid = (1..=12).contains(&month)
        && (1..=days_in_month(year, month)).contains(&day)
        && hour < 24
        && minute < 60
        && second < 60;
    valid.then(|| {
        days_from_civil(year, month, day) * SECONDS_PER_DAY + hour * 3600 + minute * 60 + second
    })
}

/// Reads ASCII digits as a number, or `None` when a byte is not a digit.
fn number(digits: &[u8]) -> Option<i64> {
    digits.iter().try_fold(0_i64, |value, byte| {
        byte.is_ascii_digit()
            .then(|| value * 10 + i64::from(byte - b'0'))
    })
}

impl Serialize for Timestamp {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Timestamp {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(de::Error::custom)
    }
}

#[cfg(feature = "schema")]
impl schemars::JsonSchema for Timestamp {
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Timestamp".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({ "type": "string", "format": "date-time" })
    }
}

/// Text that is not a time in the form [`Timestamp`] writes.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "\"{}\" is not a UTC time in the form 2026-11-09T06:12:03Z",
    Untrusted(.text)
)]
pub struct TimestampError {
    /// The rejected text.
    pub text: String,
}

/// Reports whether `year` has a 29 February in the Gregorian calendar.
fn is_leap_year(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

/// Returns the number of days in `month` (1 to 12) of `year`.
fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if is_leap_year(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Returns the days from 1970-01-01 to the date, in the proleptic Gregorian calendar.
///
/// The year is counted from March, so that the leap day is the last day of the year it ends, as in
/// Howard Hinnant's `days_from_civil`.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month_from_march = (month + 9) % 12;
    let day_of_year = (153 * month_from_march + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * DAYS_PER_ERA + day_of_era - EPOCH_DAYS_FROM_ERA_START
}

/// Returns the year, month, and day `days` after 1970-01-01, the inverse of [`days_from_civil`].
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + EPOCH_DAYS_FROM_ERA_START;
    let era = days.div_euclid(DAYS_PER_ERA);
    let day_of_era = days - era * DAYS_PER_ERA;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
    let month = if month_from_march < 10 {
        month_from_march + 3
    } else {
        month_from_march - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `2026-11-09T06:12:03Z` in seconds since the Unix epoch, from `date -u`.
    const SAMPLE_SECONDS: u64 = 1_794_204_723;

    #[test]
    fn text_and_system_time_correspond() {
        // Text, and the time in seconds after (positive) or before (negative) the epoch.
        for (text, seconds) in [
            ("1970-01-01T00:00:00Z", 0_i64),
            ("2026-11-09T06:12:03Z", 1_794_204_723),
            // The leap day of a year divisible by 400, the second before the epoch, and the ends
            // of the range (values from Python's `calendar.timegm`).
            ("2000-02-29T00:00:00Z", 951_782_400),
            ("1969-12-31T23:59:59Z", -1),
            ("0001-01-01T00:00:00Z", -62_135_596_800),
            ("0000-01-01T00:00:00Z", MIN_SECONDS),
            ("9999-12-31T23:59:59Z", MAX_SECONDS),
        ] {
            let time = if seconds < 0 {
                UNIX_EPOCH - Duration::from_secs(seconds.unsigned_abs())
            } else {
                UNIX_EPOCH + Duration::from_secs(seconds.unsigned_abs())
            };
            let parsed: Timestamp = text.parse().expect(text);
            assert_eq!(parsed.to_system_time(), time, "{text}");
            assert_eq!(
                Timestamp::from_system_time(time).to_string(),
                text,
                "{text}"
            );
        }
    }

    #[test]
    fn from_system_time_rounds_down_and_stays_in_range() {
        let half = Duration::from_millis(500);
        let sample = UNIX_EPOCH + Duration::from_secs(SAMPLE_SECONDS);
        for (time, text) in [
            (sample + half, "2026-11-09T06:12:03Z"),
            (UNIX_EPOCH - half, "1969-12-31T23:59:59Z"),
            (
                UNIX_EPOCH + Duration::from_secs(10_u64.pow(12)),
                "9999-12-31T23:59:59Z",
            ),
        ] {
            assert_eq!(Timestamp::from_system_time(time).to_string(), text);
        }
    }

    #[test]
    fn only_the_written_form_is_read() {
        for text in [
            "2026-02-30T00:00:00Z",
            "2100-02-29T00:00:00Z",
            "2026-13-01T00:00:00Z",
            "2026-11-09T24:00:00Z",
            "2026-11-09T06:60:00Z",
            "2026-11-09T06:12:60Z",
            "2026-11-09T06:12:03+09:00",
            "2026-11-09T06:12:03.5Z",
            "2026-11-09t06:12:03z",
            "2026-11-09 06:12:03Z",
            "+026-11-09T06:12:03Z",
            "",
        ] {
            assert!(text.parse::<Timestamp>().is_err(), "{text}");
        }
    }

    #[test]
    fn json_is_the_text() {
        let time: Timestamp = "2026-11-09T06:12:03Z".parse().expect("a valid time");
        let json = serde_json::to_value(time).expect("a time serializes");
        assert_eq!(json, serde_json::json!("2026-11-09T06:12:03Z"));
        assert_eq!(
            serde_json::from_value::<Timestamp>(json).expect("a valid time"),
            time
        );
        assert!(
            serde_json::from_value::<Timestamp>(serde_json::json!("2026-11-09T06:12:03+09:00"))
                .is_err(),
            "an offset other than Z is read"
        );
    }
}
