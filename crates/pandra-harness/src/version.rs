//! Harness versions as `--version` reports them, and the versions an adapter supports.

use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::str::FromStr;

use pandra_package::Untrusted;

/// Text that is not a harness version.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("\"{}\" is not a harness version", Untrusted(.text))]
pub struct VersionError {
    /// The rejected text: the first line of the output, or the word read as the version.
    pub text: String,
}

/// A harness version: `MAJOR.MINOR.PATCH`, optionally followed by a pre-release or build suffix
/// such as `-alpha.2`.
///
/// Versions compare by their three numbers only, so equality and order ignore the suffix, and a
/// pre-release counts as the release it precedes.
#[derive(Debug, Clone)]
pub struct HarnessVersion {
    major: u64,
    minor: u64,
    patch: u64,
    raw: String,
}

impl HarnessVersion {
    /// Makes the version `major.minor.patch`, as an adapter's version policy names it.
    pub fn new(major: u64, minor: u64, patch: u64) -> Self {
        Self {
            major,
            minor,
            patch,
            raw: format!("{major}.{minor}.{patch}"),
        }
    }

    /// Reads the version from what a harness printed for `--version`: the first word of the first
    /// line that starts with a digit, such as `2.1.285` in `2.1.285 (Claude Code)` and `0.167.0`
    /// in `codex-cli 0.167.0`.
    ///
    /// # Errors
    ///
    /// Returns a [`VersionError`] when the first line has no such word, or the word is not a
    /// version.
    pub fn from_output(output: &[u8]) -> Result<Self, VersionError> {
        let text = String::from_utf8_lossy(output);
        let line = text.lines().next().unwrap_or_default();
        line.split_whitespace()
            .find(|word| word.starts_with(|c: char| c.is_ascii_digit()))
            .ok_or_else(|| VersionError {
                text: line.to_owned(),
            })?
            .parse()
    }

    /// Returns the version as the harness wrote it, suffix included.
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    /// The three numbers that order versions.
    fn numbers(&self) -> (u64, u64, u64) {
        (self.major, self.minor, self.patch)
    }
}

impl FromStr for HarnessVersion {
    type Err = VersionError;

    /// Reads `MAJOR.MINOR.PATCH` in decimal digits, optionally followed by `-` or `+` and a suffix
    /// of ASCII letters, digits, `.`, `-`, and `+`.
    fn from_str(text: &str) -> Result<Self, VersionError> {
        let error = || VersionError {
            text: text.to_owned(),
        };
        let core = match text.find(['-', '+']) {
            Some(start) if is_suffix(&text[start + 1..]) => &text[..start],
            Some(_) => return Err(error()),
            None => text,
        };
        let mut numbers = core.split('.').map(number);
        let (Some(Some(major)), Some(Some(minor)), Some(Some(patch)), None) = (
            numbers.next(),
            numbers.next(),
            numbers.next(),
            numbers.next(),
        ) else {
            return Err(error());
        };
        Ok(Self {
            major,
            minor,
            patch,
            raw: text.to_owned(),
        })
    }
}

/// Reads one number of a version: decimal digits only, so `+5` and the empty text are refused.
fn number(digits: &str) -> Option<u64> {
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// Reports whether `suffix` is a pre-release or build suffix: one or more ASCII letters, digits,
/// `.`, `-`, and `+`. The charset keeps the version safe to show as it is.
fn is_suffix(suffix: &str) -> bool {
    !suffix.is_empty()
        && suffix
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'+'))
}

impl PartialEq for HarnessVersion {
    fn eq(&self, other: &Self) -> bool {
        self.numbers() == other.numbers()
    }
}

impl Eq for HarnessVersion {}

impl PartialOrd for HarnessVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for HarnessVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        self.numbers().cmp(&other.numbers())
    }
}

impl Hash for HarnessVersion {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.numbers().hash(state);
    }
}

impl fmt::Display for HarnessVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

/// Why an adapter does not run a harness version.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VersionProblem {
    /// The version is older than the oldest the adapter supports.
    #[error("versions older than {lower_bound} are not supported")]
    TooOld {
        /// The oldest supported version.
        lower_bound: HarnessVersion,
    },
    /// The version is known not to work with the adapter.
    #[error("this version is known to be incompatible")]
    Incompatible,
}

/// The versions an adapter supports: every version from its lower bound on, except the known
/// incompatible ones. There is no upper bound, so newer versions run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionPolicy {
    /// The oldest supported version.
    pub lower_bound: HarnessVersion,
    /// Versions at or above the lower bound that are known not to work.
    pub incompatible: Vec<HarnessVersion>,
}

impl VersionPolicy {
    /// Every version from `major.minor.patch` on, with none known to be incompatible.
    #[must_use]
    pub fn from_lower_bound(major: u64, minor: u64, patch: u64) -> Self {
        Self {
            lower_bound: HarnessVersion::new(major, minor, patch),
            incompatible: Vec::new(),
        }
    }

    /// Checks that the adapter supports `version`.
    ///
    /// # Errors
    ///
    /// Returns [`VersionProblem::TooOld`] below the lower bound and
    /// [`VersionProblem::Incompatible`] for a listed version.
    pub fn check(&self, version: &HarnessVersion) -> Result<(), VersionProblem> {
        if *version < self.lower_bound {
            return Err(VersionProblem::TooOld {
                lower_bound: self.lower_bound.clone(),
            });
        }
        if self.incompatible.contains(version) {
            return Err(VersionProblem::Incompatible);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_read_from_the_output() {
        let rows: [(&str, Option<(HarnessVersion, &str)>); 6] = [
            (
                "2.1.285 (Claude Code)\n",
                Some((HarnessVersion::new(2, 1, 285), "2.1.285")),
            ),
            (
                "codex-cli 0.167.0\n",
                Some((HarnessVersion::new(0, 167, 0), "0.167.0")),
            ),
            (
                "0.168.0-alpha.2\n",
                Some((HarnessVersion::new(0, 168, 0), "0.168.0-alpha.2")),
            ),
            ("Claude Code\n", None),
            ("2.1\n", None),
            ("", None),
        ];
        for (output, want) in rows {
            let got = HarnessVersion::from_output(output.as_bytes());
            match (got, want) {
                (Ok(got), Some((version, raw))) => {
                    assert_eq!(got, version, "{output:?}");
                    assert_eq!(got.as_str(), raw, "{output:?}");
                }
                (Err(_), None) => {}
                (got, want) => panic!("{output:?}: got {got:?}, want {want:?}"),
            }
        }
    }

    #[test]
    fn the_policy_refuses_old_and_incompatible_versions() {
        let policy = VersionPolicy {
            lower_bound: HarnessVersion::new(2, 1, 285),
            incompatible: vec![HarnessVersion::new(2, 1, 300)],
        };
        let too_old = Err(VersionProblem::TooOld {
            lower_bound: HarnessVersion::new(2, 1, 285),
        });
        let rows = [
            (HarnessVersion::new(2, 1, 284), too_old.clone()),
            (HarnessVersion::new(2, 0, 300), too_old),
            (HarnessVersion::new(2, 1, 285), Ok(())),
            (HarnessVersion::new(3, 0, 0), Ok(())),
            (
                HarnessVersion::new(2, 1, 300),
                Err(VersionProblem::Incompatible),
            ),
        ];
        for (version, want) in rows {
            assert_eq!(policy.check(&version), want, "{version}");
        }
    }
}
