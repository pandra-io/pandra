//! Sizes of memory as the configuration and the command line write them.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The largest number of MiB whose bytes a `u64` holds.
const MAX_MIB: u64 = u64::MAX >> 20;

/// A size of memory, a whole number of MiB from 1 whose bytes fit in a `u64`, written as
/// `512MiB` or `8GiB`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MemorySize(u64);

impl MemorySize {
    /// The size of `mib` MiB.
    ///
    /// # Errors
    ///
    /// [`ParseMemorySizeError`] for 0, and for a size whose bytes do not fit in a `u64`.
    pub fn try_from_mib(mib: u64) -> Result<Self, ParseMemorySizeError> {
        if (1..=MAX_MIB).contains(&mib) {
            Ok(Self(mib))
        } else {
            Err(ParseMemorySizeError)
        }
    }

    /// The size in bytes.
    pub const fn as_bytes(self) -> u64 {
        self.0 << 20
    }
}

impl fmt::Display for MemorySize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.is_multiple_of(1024) {
            write!(f, "{}GiB", self.0 / 1024)
        } else {
            write!(f, "{}MiB", self.0)
        }
    }
}

impl FromStr for MemorySize {
    type Err = ParseMemorySizeError;

    fn from_str(s: &str) -> Result<Self, ParseMemorySizeError> {
        let (number, per_unit) = if let Some(number) = s.strip_suffix("GiB") {
            (number, 1024)
        } else if let Some(number) = s.strip_suffix("MiB") {
            (number, 1)
        } else {
            return Err(ParseMemorySizeError);
        };
        // `u64::from_str` takes a leading `+`, and a leading zero would let one size have two
        // spellings.
        if number.is_empty()
            || number.starts_with('0')
            || !number.bytes().all(|byte| byte.is_ascii_digit())
        {
            return Err(ParseMemorySizeError);
        }
        let mib = number
            .parse::<u64>()
            .ok()
            .and_then(|number| number.checked_mul(per_unit))
            .ok_or(ParseMemorySizeError)?;
        Self::try_from_mib(mib)
    }
}

impl Serialize for MemorySize {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for MemorySize {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(feature = "schema")]
impl schemars::JsonSchema for MemorySize {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "MemorySize".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "description": "A size of memory: a whole number of MiB or GiB, such as 512MiB or 8GiB",
            "type": "string",
            "pattern": "^[1-9][0-9]*(MiB|GiB)$"
        })
    }
}

/// Text or a number of MiB that is not a size of memory; the message names no text, which a
/// caller shows escaped beside it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("expected a whole number of MiB or GiB, from 1MiB, such as 512MiB or 8GiB")]
pub struct ParseMemorySizeError;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse() {
        let accepted = [("512MiB", 512), ("8GiB", 8 * 1024)];
        for (text, mib) in accepted {
            assert_eq!(
                text.parse::<MemorySize>().map(MemorySize::as_bytes),
                Ok(mib << 20),
                "{text}"
            );
        }
        let refused = [
            "8gib",
            "8 GiB",
            "0GiB",
            "08GiB",
            "1.5GiB",
            "8G",
            "8",
            "99999999999GiB",
            "",
            "GiB",
            "+8GiB",
        ];
        for text in refused {
            assert!(text.parse::<MemorySize>().is_err(), "{text:?} was accepted");
        }
        assert_eq!(
            "8G".parse::<MemorySize>()
                .map_err(|error| error.to_string()),
            Err(
                "expected a whole number of MiB or GiB, from 1MiB, such as 512MiB or 8GiB"
                    .to_owned()
            )
        );
    }

    #[test]
    fn display() {
        let rows = [(4096, "4GiB"), (1536, "1536MiB"), (1, "1MiB")];
        for (mib, text) in rows {
            let size = MemorySize::try_from_mib(mib).expect("in range");
            assert_eq!(size.to_string(), text);
            assert_eq!(
                serde_json::to_value(size).expect("serializes"),
                serde_json::json!(text)
            );
            assert_eq!(
                serde_json::from_value::<MemorySize>(serde_json::json!(text)).ok(),
                Some(size)
            );
        }
    }

    #[test]
    fn bounds() {
        assert!(MemorySize::try_from_mib(0).is_err());
        let largest = MemorySize::try_from_mib(17_592_186_044_415).expect("the largest size");
        assert_eq!(largest.as_bytes(), 0xFFFF_FFFF_FFF0_0000);
        assert_eq!(largest.to_string(), "17592186044415MiB");
        assert_eq!("17592186044415MiB".parse::<MemorySize>(), Ok(largest));
        assert!(MemorySize::try_from_mib(17_592_186_044_416).is_err());
        assert!("17592186044416MiB".parse::<MemorySize>().is_err());
        assert!("17179869184GiB".parse::<MemorySize>().is_err());
    }
}
