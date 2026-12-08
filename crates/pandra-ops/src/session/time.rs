//! Times as the list commands show them: how long ago, in the largest whole unit.

use std::time::SystemTime;

use pandra_protocol::Timestamp;

use crate::session::count;

const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;
const YEAR: u64 = 365 * DAY;

/// How many days ago a time is still shown as days; older ones are shown as their date.
const MAX_DAYS: u64 = 30;

/// The length of the `YYYY-MM-DD` part of a timestamp's text.
const DATE_LEN: usize = 10;

/// Shows `then` relative to `now`: `12 seconds ago`, `5 minutes ago`, `3 hours ago`, `2 days ago`
/// for the first 30 days, and after that its date, such as `2026-09-30`. A time after `now`
/// counts as `0 seconds ago`.
pub fn relative_time(then: &Timestamp, now: SystemTime) -> String {
    let elapsed = now
        .duration_since(then.to_system_time())
        .map_or(0, |elapsed| elapsed.as_secs());
    let (n, unit) = match elapsed {
        0..MINUTE => (elapsed, "second"),
        MINUTE..HOUR => (elapsed / MINUTE, "minute"),
        HOUR..DAY => (elapsed / HOUR, "hour"),
        _ if elapsed / DAY < MAX_DAYS => (elapsed / DAY, "day"),
        _ => return then.to_string()[..DATE_LEN].to_owned(),
    };
    // Fewer than 60 of any unit, so it fits any `usize`.
    let n = usize::try_from(n).unwrap_or(usize::MAX);
    format!("{} ago", count(n, unit))
}

/// Shows `then` relative to `now` in the largest whole unit, with no space, for a cell of a
/// list: `45s`, `2m`, `3h`, `5d`, and `2y` from 365 days. A time after `now` reads `0s`.
pub fn short_time(then: &Timestamp, now: SystemTime) -> String {
    let elapsed = now
        .duration_since(then.to_system_time())
        .map_or(0, |elapsed| elapsed.as_secs());
    let (n, unit) = match elapsed {
        0..MINUTE => (elapsed, 's'),
        MINUTE..HOUR => (elapsed / MINUTE, 'm'),
        HOUR..DAY => (elapsed / HOUR, 'h'),
        DAY..YEAR => (elapsed / DAY, 'd'),
        _ => (elapsed / YEAR, 'y'),
    };
    format!("{n}{unit}")
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn relative_times() {
        let then: Timestamp = "2026-10-01T12:00:00Z".parse().expect("a valid time");
        let after = |seconds| then.to_system_time() + Duration::from_secs(seconds);
        for (seconds, shown) in [
            (12, "12 seconds ago"),
            (1, "1 second ago"),
            (5 * MINUTE, "5 minutes ago"),
            (3 * HOUR, "3 hours ago"),
            (2 * DAY, "2 days ago"),
            (29 * DAY, "29 days ago"),
            (40 * DAY, "2026-10-01"),
        ] {
            assert_eq!(relative_time(&then, after(seconds)), shown);
        }
        let before = then.to_system_time() - Duration::from_secs(5);
        assert_eq!(relative_time(&then, before), "0 seconds ago");
    }

    #[test]
    fn short_times() {
        let then: Timestamp = "2026-10-01T12:00:00Z".parse().expect("a valid time");
        let after = |seconds| then.to_system_time() + Duration::from_secs(seconds);
        for (seconds, shown) in [
            (45, "45s"),
            (59, "59s"),
            (60, "1m"),
            (3_599, "59m"),
            (3_600, "1h"),
            (86_399, "23h"),
            (86_400, "1d"),
            (364 * 86_400, "364d"),
            (365 * 86_400, "1y"),
        ] {
            assert_eq!(
                short_time(&then, after(seconds)),
                shown,
                "{seconds} seconds"
            );
        }
        let before = then.to_system_time() - Duration::from_secs(5);
        assert_eq!(short_time(&then, before), "0s");
    }
}
