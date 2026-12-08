//! RFC 3339 times as harnesses record them and users type them.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use pandra_protocol::{Timestamp, parse_rfc3339};
use proptest::prelude::*;

/// `2026-11-17T07:21:49Z` in seconds since the Unix epoch, from `date -u -d`.
const SAMPLE: u64 = 1_794_900_109;

fn at(seconds: u64, nanos: u32) -> SystemTime {
    UNIX_EPOCH + Duration::new(seconds, nanos)
}

#[test]
fn fractions_are_kept_to_the_nanosecond() {
    for (text, time) in [
        ("2026-11-17T07:21:49.7Z", at(SAMPLE, 700_000_000)),
        ("2026-11-17T07:21:49.799Z", at(SAMPLE, 799_000_000)),
        ("2026-11-17T07:21:49.000000001Z", at(SAMPLE, 1)),
        ("2026-11-17T07:21:49.1234567891Z", at(SAMPLE, 123_456_789)),
    ] {
        assert_eq!(parse_rfc3339(text), Some(time), "{text}");
    }
}

#[test]
fn lowercase_separators_and_offsets_name_the_same_instant() {
    for text in [
        "2026-11-17t07:21:49z",
        "2026-11-17T16:21:49+09:00",
        "2026-11-17T06:51:49-00:30",
        "2026-11-17T07:21:49-00:00",
    ] {
        assert_eq!(parse_rfc3339(text), Some(at(SAMPLE, 0)), "{text}");
    }
}

#[test]
fn a_time_before_the_epoch_keeps_its_fraction() {
    assert_eq!(
        parse_rfc3339("1969-12-31T23:59:59.25Z"),
        Some(UNIX_EPOCH - Duration::from_millis(750))
    );
}

#[test]
fn other_text_is_refused() {
    for text in [
        "2026-11-17T07:21:49",
        "2026-11-17T07:21:49+24:00",
        "2026-11-17T07:21:49+09:60",
        "2026-11-17T07:21:49+0900",
        "2026-11-17T07:21:60Z",
        "2026-02-29T00:00:00Z",
        "2026-11-17T07:21:49.Z",
        "2026-11-17 07:21:49Z",
        "2026-11-17T07:21:49ZZ",
        "9999-12-31T23:30:00-01:00",
        "0000-01-01T00:30:00+01:00",
        "",
    ] {
        assert_eq!(parse_rfc3339(text), None, "{text}");
    }
}

#[test]
fn the_edges_of_the_years_are_read() {
    for (text, timestamp) in [
        ("9999-12-31T22:59:59-01:00", "9999-12-31T23:59:59Z"),
        ("0000-01-01T01:00:00+01:00", "0000-01-01T00:00:00Z"),
    ] {
        let timestamp: Timestamp = timestamp.parse().expect("a valid time");
        assert_eq!(
            parse_rfc3339(text),
            Some(timestamp.to_system_time()),
            "{text}"
        );
    }
}

proptest! {
    /// Every time [`Timestamp`] writes is read back as the same instant.
    #[test]
    fn a_written_timestamp_reads_back(seconds in -62_167_219_200_i64..=253_402_300_799) {
        let time = if seconds < 0 {
            UNIX_EPOCH - Duration::from_secs(seconds.unsigned_abs())
        } else {
            UNIX_EPOCH + Duration::from_secs(seconds.unsigned_abs())
        };
        let timestamp = Timestamp::from_system_time(time);
        prop_assert_eq!(parse_rfc3339(&timestamp.to_string()), Some(timestamp.to_system_time()));
    }
}
