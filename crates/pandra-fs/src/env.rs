//! A snapshot of the process environment, taken once by the frontend.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fmt;

use thiserror::Error;

/// The environment variables of the process at the time of the snapshot.
#[derive(Clone, Default)]
pub struct EnvVars(BTreeMap<OsString, OsString>);

/// Shows only the number of variables: values can be credentials.
impl fmt::Debug for EnvVars {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "EnvVars({} variables)", self.0.len())
    }
}

/// A boolean variable holds a value that is neither true nor false.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("the environment variable holds neither a true nor a false value")]
pub struct EnvFlagError {
    /// The name of the variable.
    pub name: String,
    /// The value it holds.
    pub value: OsString,
}

impl EnvVars {
    /// Builds a snapshot from name and value pairs; a later pair replaces an earlier one with the
    /// same name.
    pub fn from_vars(vars: impl IntoIterator<Item = (OsString, OsString)>) -> Self {
        Self(vars.into_iter().collect())
    }

    /// The value of a variable, or `None` when it is unset.
    pub fn get(&self, name: &str) -> Option<&OsStr> {
        self.0.get(OsStr::new(name)).map(OsString::as_os_str)
    }

    /// The value of a variable, or `None` when it is unset or not UTF-8.
    pub fn get_str(&self, name: &str) -> Option<&str> {
        self.get(name)?.to_str()
    }

    /// Every variable, ordered by name.
    pub fn iter(&self) -> impl Iterator<Item = (&OsStr, &OsStr)> {
        self.0
            .iter()
            .map(|(name, value)| (name.as_os_str(), value.as_os_str()))
    }

    /// Every variable as an owned pair, ordered by name, as a child's environment takes them.
    pub fn to_pairs(&self) -> Vec<(OsString, OsString)> {
        self.0
            .iter()
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect()
    }

    /// Reads a boolean variable: `1`, `true`, `yes`, and `on` are true; `0`, `false`, `no`, and
    /// `off` are false, in lowercase only; an unset or empty variable is `None`.
    ///
    /// # Errors
    ///
    /// When the variable holds any other value.
    pub fn flag(&self, name: &str) -> Result<Option<bool>, EnvFlagError> {
        let Some(value) = self.get(name).filter(|value| !value.is_empty()) else {
            return Ok(None);
        };
        match value.to_str() {
            Some("1" | "true" | "yes" | "on") => Ok(Some(true)),
            Some("0" | "false" | "no" | "off") => Ok(Some(false)),
            _ => Err(EnvFlagError {
                name: name.to_owned(),
                value: value.to_owned(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> EnvVars {
        EnvVars::from_vars(
            pairs
                .iter()
                .map(|(name, value)| (name.into(), value.into())),
        )
    }

    #[test]
    fn flag_reads_the_documented_spellings() {
        let cases = [
            ("1", Ok(Some(true))),
            ("true", Ok(Some(true))),
            (
                "YES",
                Err(EnvFlagError {
                    name: "FLAG".into(),
                    value: "YES".into(),
                }),
            ),
            ("on", Ok(Some(true))),
            ("0", Ok(Some(false))),
            (
                "False",
                Err(EnvFlagError {
                    name: "FLAG".into(),
                    value: "False".into(),
                }),
            ),
            ("no", Ok(Some(false))),
            ("off", Ok(Some(false))),
            ("", Ok(None)),
            (
                "maybe",
                Err(EnvFlagError {
                    name: "FLAG".into(),
                    value: "maybe".into(),
                }),
            ),
        ];
        for (value, expected) in cases {
            assert_eq!(
                env(&[("FLAG", value)]).flag("FLAG"),
                expected,
                "value {value:?}"
            );
        }
        assert_eq!(env(&[]).flag("FLAG"), Ok(None), "unset");
    }

    #[test]
    fn get_str_skips_values_that_are_not_utf8() {
        use std::os::unix::ffi::OsStringExt as _;
        let vars = EnvVars::from_vars([
            ("A".into(), "x".into()),
            ("B".into(), OsString::from_vec(vec![0xff])),
        ]);
        assert_eq!(vars.get_str("A"), Some("x"));
        assert_eq!(vars.get_str("B"), None);
        assert!(vars.get("B").is_some(), "get still returns the raw value");
    }
}
