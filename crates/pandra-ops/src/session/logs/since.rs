//! `--since`: an RFC 3339 time, or a duration before now as `docker logs --since` takes it.

use std::str::FromStr;
use std::time::{Duration, SystemTime};

use pandra_protocol::parse_rfc3339;

/// Seconds in a minute and in an hour.
const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;

/// The earliest time whose entries the log shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Since {
    /// A time.
    At(SystemTime),
    /// A duration before now.
    Ago(Duration),
}

/// Text that is neither an RFC 3339 time nor a duration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ParseSinceError {
    /// Neither form.
    #[error(
        "expected an RFC 3339 time, such as 2026-11-17T06:10:03Z, or a duration in s, m, and h, \
         such as 10m or 1h30m"
    )]
    Invalid,
    /// A duration too long to count.
    #[error("the duration is too long")]
    Overflow,
}

impl Since {
    /// The earliest time shown at `now`, or `None` for a duration that reaches before the
    /// earliest time there is, which keeps every entry.
    pub(super) fn cutoff(self, now: SystemTime) -> Option<SystemTime> {
        match self {
            Self::At(time) => Some(time),
            Self::Ago(duration) => now.checked_sub(duration),
        }
    }
}

impl FromStr for Since {
    type Err = ParseSinceError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match duration(text) {
            Ok(duration) => Ok(Self::Ago(duration)),
            Err(ParseSinceError::Overflow) => Err(ParseSinceError::Overflow),
            Err(ParseSinceError::Invalid) => parse_rfc3339(text)
                .map(Self::At)
                .ok_or(ParseSinceError::Invalid),
        }
    }
}

/// A duration of whole numbers, each followed by `s`, `m`, or `h`, such as `1h30m`.
fn duration(text: &str) -> Result<Duration, ParseSinceError> {
    let mut rest = text;
    let mut seconds: u64 = 0;
    if rest.is_empty() {
        return Err(ParseSinceError::Invalid);
    }
    while !rest.is_empty() {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let (number, after) = rest.split_at(digits);
        let mut units = after.chars();
        let unit = match units.next() {
            Some('s') => 1,
            Some('m') => MINUTE,
            Some('h') => HOUR,
            _ => return Err(ParseSinceError::Invalid),
        };
        if number.is_empty() {
            return Err(ParseSinceError::Invalid);
        }
        let number: u64 = number.parse().map_err(|_| ParseSinceError::Overflow)?;
        seconds = number
            .checked_mul(unit)
            .and_then(|part| seconds.checked_add(part))
            .ok_or(ParseSinceError::Overflow)?;
        rest = units.as_str();
    }
    Ok(Duration::from_secs(seconds))
}
