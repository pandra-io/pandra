//! SHA-256 digests in the `sha256:<hex>` form used across the package format.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use sha2::Digest as _;

use crate::hex::{decode_lower_hex, to_lower_hex};

/// The prefix of the textual form of a digest.
const PREFIX: &str = "sha256:";

/// The length in bytes of a SHA-256 digest.
const LEN: usize = 32;

/// The hexadecimal digits the short form of a digest keeps.
const SHORT_DIGITS: usize = 12;

/// A SHA-256 digest, written as `sha256:` followed by 64 lowercase hexadecimal digits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Digest([u8; LEN]);

/// The reason a string is not a valid digest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DigestError {
    /// The string does not start with `sha256:`.
    #[error("digest must start with `sha256:`")]
    MissingPrefix,
    /// The part after the prefix is not exactly 64 characters.
    #[error("digest must have 64 hex digits after `sha256:`")]
    BadLength,
    /// The part after the prefix has a character other than `0-9` and `a-f`.
    #[error("digest hex digits must be lowercase `0-9a-f`")]
    BadHex,
}

impl Digest {
    /// Computes the SHA-256 digest of `bytes`.
    pub fn sha256(bytes: &[u8]) -> Self {
        Self(sha2::Sha256::digest(bytes).into())
    }

    /// The digest whose SHA-256 bytes are `bytes`.
    pub fn from_bytes(bytes: [u8; LEN]) -> Self {
        Self(bytes)
    }

    /// The SHA-256 bytes.
    pub fn as_bytes(&self) -> &[u8; LEN] {
        &self.0
    }

    /// Returns the 64 lowercase hexadecimal digits, without the `sha256:` prefix.
    pub fn hex(&self) -> String {
        to_lower_hex(&self.0)
    }

    /// `sha256:` and the first 12 hexadecimal digits, as people read a digest.
    pub fn short(&self) -> String {
        let mut text = self.to_string();
        text.truncate(PREFIX.len() + SHORT_DIGITS);
        text
    }
}

impl fmt::Display for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{PREFIX}{}", self.hex())
    }
}

impl FromStr for Digest {
    type Err = DigestError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let hex = s.strip_prefix(PREFIX).ok_or(DigestError::MissingPrefix)?;
        if hex.len() != LEN * 2 {
            return Err(DigestError::BadLength);
        }
        decode_lower_hex(hex).map(Self).ok_or(DigestError::BadHex)
    }
}

impl Serialize for Digest {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Digest {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        s.parse().map_err(de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_of_empty_input_is_the_known_digest() {
        assert_eq!(
            Digest::sha256(b"").to_string(),
            "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn the_short_form_keeps_the_first_12_digits() {
        assert_eq!(Digest::sha256(b"").short(), "sha256:e3b0c44298fc");
    }

    #[test]
    fn text_and_json_forms_round_trip() {
        let d = Digest::sha256(b"abc");
        let text = d.to_string();
        assert_eq!(text.parse::<Digest>().unwrap(), d);
        let json = serde_json::to_value(d).unwrap();
        assert_eq!(json, serde_json::Value::String(text));
        assert_eq!(serde_json::from_value::<Digest>(json).unwrap(), d);
        let upper = serde_json::Value::String(d.to_string().to_uppercase());
        assert!(
            serde_json::from_value::<Digest>(upper).is_err(),
            "malformed string"
        );
    }

    #[test]
    fn rejects_malformed_digests() {
        let upper = "sha256:E3B0C44298FC1C149AFBF4C8996FB92427AE41E4649B934CA495991B7852B855";
        assert!(upper.parse::<Digest>().is_err(), "uppercase hex");
        assert!("sha512:00".parse::<Digest>().is_err(), "other algorithm");
        let short = format!("sha256:{}", "a".repeat(63));
        assert!(short.parse::<Digest>().is_err(), "63 digits");
    }
}
