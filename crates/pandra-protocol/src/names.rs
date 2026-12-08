//! Local names, the names `pandra build` and `pandra agent load` give packages in the store, and
//! the names of configuration parts such as logical secrets.

use std::fmt;
use std::str::FromStr;

use pandra_package::{AgentName, NameError};
use serde::{Deserialize, Serialize};

/// The header of the plugin table `name`: `[plugins.demo]`, or `[plugins."a.b"]` for a name that
/// is no bare TOML key. A namespace holds no `"` or `\`, so the quotes need no escape.
pub fn plugin_header(name: &str) -> String {
    let bare = name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if bare {
        format!("[plugins.{name}]")
    } else {
        format!("[plugins.\"{name}\"]")
    }
}

/// The name of a package in the store, which commands take as a reference and the configuration's
/// `[agents."<name>"]` matches.
///
/// It follows the manifest `name` grammar, so it never contains `/` and never looks like a path or
/// a remote reference. Ordering is byte-wise.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct LocalName(AgentName);

impl LocalName {
    /// Checks `name` against the manifest `name` grammar.
    ///
    /// # Errors
    ///
    /// Returns a [`NameError`] when `name` is not 1 to 64 characters from `[a-z0-9-]`, starting and
    /// ending with a letter or digit, with no `--`.
    pub fn try_new(name: &str) -> Result<Self, NameError> {
        name.parse().map(Self)
    }

    /// Returns the name as a string.
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl FromStr for LocalName {
    type Err = NameError;

    fn from_str(s: &str) -> Result<Self, NameError> {
        Self::try_new(s)
    }
}

impl From<AgentName> for LocalName {
    fn from(name: AgentName) -> Self {
        Self(name)
    }
}

impl fmt::Display for LocalName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The longest configuration part name, in bytes.
pub const MAX_PART_NAME: usize = 64;

/// Whether `name` is a configuration part name: 1 to 64 bytes, the first in `a-z0-9`, all in
/// `a-z0-9-`.
///
/// Logical secrets, targets, and MCP configurations share this grammar.
pub fn is_part_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    (1..=MAX_PART_NAME).contains(&bytes.len())
        && bytes[0] != b'-'
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// A logical secret's name: 1 to 64 characters of `a-z`, `0-9`, and `-`, starting with a letter
/// or digit.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SecretName(String);

impl SecretName {
    /// Checks `name` against the secret name grammar.
    ///
    /// # Errors
    ///
    /// Returns a [`SecretNameError`] when `name` is not a configuration part name.
    pub fn try_new(name: &str) -> Result<Self, SecretNameError> {
        Self::try_from(name.to_owned())
    }

    /// Returns the name as a string.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The variable that overrides the secret's source: `PANDRA_SECRET_` plus the name in upper
    /// case with `-` as `_`.
    pub fn env_var(&self) -> String {
        let mut var = String::from("PANDRA_SECRET_");
        var.extend(self.0.chars().map(|c| match c {
            '-' => '_',
            c => c.to_ascii_uppercase(),
        }));
        var
    }
}

impl fmt::Display for SecretName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for SecretName {
    type Err = SecretNameError;

    fn from_str(s: &str) -> Result<Self, SecretNameError> {
        Self::try_new(s)
    }
}

impl TryFrom<String> for SecretName {
    type Error = SecretNameError;

    fn try_from(name: String) -> Result<Self, SecretNameError> {
        if is_part_name(&name) {
            Ok(Self(name))
        } else {
            Err(SecretNameError { name })
        }
    }
}

impl From<SecretName> for String {
    fn from(name: SecretName) -> Self {
        name.0
    }
}

/// A name outside the secret name grammar.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("a secret name is 1 to 64 characters of a-z, 0-9, and -, starting with a letter or digit")]
pub struct SecretNameError {
    /// The name as given.
    pub name: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_is_the_name_and_reading_checks_the_grammar() {
        let name = LocalName::try_new("reviewer").expect("a valid name");
        let json = serde_json::to_value(&name).expect("a name serializes");
        assert_eq!(json, serde_json::json!("reviewer"));
        assert_eq!(
            serde_json::from_value::<LocalName>(json).expect("a valid name"),
            name
        );
        assert!(
            serde_json::from_value::<LocalName>(serde_json::json!("Reviewer")).is_err(),
            "a name outside the grammar is read"
        );
    }

    #[test]
    fn secret_names_follow_the_grammar() {
        for ok in ["a", "github-token", "x1-2y", &"a".repeat(64)] {
            assert!(SecretName::try_new(ok).is_ok(), "{ok}");
        }
        for bad in ["", "-a", "A", "a_b", "a b", "a.b", &"a".repeat(65)] {
            assert_eq!(SecretName::try_new(bad).unwrap_err().name, bad);
        }
    }

    #[test]
    fn env_var_maps_the_name() {
        assert_eq!(
            SecretName::try_new("github-token").unwrap().env_var(),
            "PANDRA_SECRET_GITHUB_TOKEN"
        );
    }
}
