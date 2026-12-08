//! The duration a wait's `--timeout` takes.

use std::time::Duration;

/// Parses a `--timeout` of `session wait` or `quest wait`: a whole number above 0 and one unit,
/// `s`, `m`, or `h`.
///
/// # Errors
///
/// The message that says why `text` is no such duration.
pub fn parse_duration(text: &str) -> Result<Duration, String> {
    let (number, scale) = [("s", 1), ("m", 60), ("h", 3600)]
        .into_iter()
        .find_map(|(unit, scale)| Some((text.strip_suffix(unit)?, scale)))
        .filter(|(number, _)| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(|| {
            format!(
                "`{text}` is no duration; write a whole number and a unit s, m, or h, such as 90s"
            )
        })?;
    let seconds = number
        .parse::<u64>()
        .ok()
        .and_then(|number| number.checked_mul(scale))
        .ok_or_else(|| format!("`{text}` is too long a duration"))?;
    if seconds == 0 {
        return Err("the duration must be longer than 0".to_owned());
    }
    Ok(Duration::from_secs(seconds))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_duration_is_a_whole_number_and_a_unit() {
        assert_eq!(parse_duration("90s"), Ok(Duration::from_secs(90)));
        assert_eq!(parse_duration("10m"), Ok(Duration::from_secs(600)));
        assert_eq!(parse_duration("2h"), Ok(Duration::from_secs(7200)));
        for refused in [
            "0s",
            "10",
            "1.5m",
            "10d",
            "s",
            "",
            "+5s",
            "18446744073709551615m",
            "5é",
        ] {
            assert!(parse_duration(refused).is_err(), "{refused}");
        }
    }
}
