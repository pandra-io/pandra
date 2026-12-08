//! Validated names of agents, skills, namespaces, MCP servers, and environment variables
//! (specification sections 3 and 5).

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::display::Untrusted;

/// The most characters in an agent or skill name.
const MAX_AGENT_NAME_CHARS: usize = 64;

/// The most characters in a namespace.
const MAX_NAMESPACE_CHARS: usize = 64;

/// What a name names, which decides its grammar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameKind {
    /// The `name` of a manifest.
    Agent,
    /// A skill directory and its `SKILL.md` name.
    Skill,
    /// A key of `mcpServers`.
    Server,
    /// An environment variable.
    EnvVar,
    /// A key of a manifest's `namespaces`.
    Namespace,
}

impl NameKind {
    /// The grammar, as the specification states it.
    #[must_use]
    pub fn rule(self) -> &'static str {
        match self {
            Self::Agent | Self::Skill => {
                "must be 1 to 64 characters from [a-z0-9-], starting and ending with a letter or digit, with no `--`"
            }
            Self::Server => "must match [a-z0-9][a-z0-9_-]*",
            Self::EnvVar => "must match [A-Za-z_][A-Za-z0-9_]*",
            Self::Namespace => {
                "must be 1 to 64 characters from [A-Za-z0-9._-], starting and ending with a letter or digit"
            }
        }
    }

    /// Reports whether `name` follows the grammar of this kind.
    fn accepts(self, name: &str) -> bool {
        let bytes = name.as_bytes();
        let lower_or_digit = |b: &u8| b.is_ascii_lowercase() || b.is_ascii_digit();
        match self {
            Self::Agent | Self::Skill => {
                // Every byte is ASCII once the first check passes, so bytes count characters.
                bytes.iter().all(|b| lower_or_digit(b) || *b == b'-')
                    && (1..=MAX_AGENT_NAME_CHARS).contains(&bytes.len())
                    && bytes.first().is_some_and(lower_or_digit)
                    && bytes.last().is_some_and(lower_or_digit)
                    && !name.contains("--")
            }
            Self::Server => bytes.split_first().is_some_and(|(first, rest)| {
                lower_or_digit(first)
                    && rest
                        .iter()
                        .all(|b| lower_or_digit(b) || *b == b'_' || *b == b'-')
            }),
            Self::EnvVar => bytes.split_first().is_some_and(|(first, rest)| {
                (first.is_ascii_alphabetic() || *first == b'_')
                    && rest.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_')
            }),
            Self::Namespace => {
                // Every byte is ASCII once the first check passes, so bytes count characters.
                bytes
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
                    && (1..=MAX_NAMESPACE_CHARS).contains(&bytes.len())
                    && bytes.first().is_some_and(u8::is_ascii_alphanumeric)
                    && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
            }
        }
    }
}

impl fmt::Display for NameKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Agent => "agent name",
            Self::Skill => "skill name",
            Self::Server => "MCP server name",
            Self::EnvVar => "environment variable name",
            Self::Namespace => "namespace",
        })
    }
}

/// A string that does not follow the grammar of a name.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid {kind} \"{}\": {}", Untrusted(.value), .kind.rule())]
pub struct NameError {
    /// What the string was meant to name.
    pub kind: NameKind,
    /// The rejected string.
    pub value: String,
}

/// Defines a validated name newtype whose grammar is that of `$kind`.
macro_rules! name {
    ($(#[$doc:meta])* $name:ident, $kind:expr) => {
        $(#[$doc])*
        ///
        /// Ordering is byte-wise.
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(try_from = "String")]
        pub struct $name(String);

        impl $name {
            /// Returns the name as a string.
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl TryFrom<String> for $name {
            type Error = NameError;

            fn try_from(value: String) -> Result<Self, NameError> {
                if $kind.accepts(&value) {
                    Ok(Self(value))
                } else {
                    Err(NameError { kind: $kind, value })
                }
            }
        }

        impl FromStr for $name {
            type Err = NameError;

            fn from_str(s: &str) -> Result<Self, NameError> {
                Self::try_from(s.to_owned())
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

name! {
    /// An agent name: 1 to 64 characters from `[a-z0-9-]`, starting and ending with a letter or
    /// digit, with no `--`.
    AgentName, NameKind::Agent
}

name! {
    /// A skill name, which follows the grammar of the manifest's `name` (section 3), as
    /// [`AgentName`] does.
    SkillName, NameKind::Skill
}

name! {
    /// The namespace of a bundle of skills, such as a plugin's name: 1 to 64 characters from
    /// `[A-Za-z0-9._-]`, starting and ending with a letter or digit.
    Namespace, NameKind::Namespace
}

name! {
    /// The name of an MCP server as the harness sees it, matching `[a-z0-9][a-z0-9_-]*`.
    ServerName, NameKind::Server
}

impl ServerName {
    /// Whether the name is reserved for Pandra's answer tool: it starts with `pandra-answer` or
    /// `pandra_answer`, which harnesses that write `-` as `_` in a tool's name cannot tell apart.
    pub fn is_reserved(&self) -> bool {
        ["pandra-answer", "pandra_answer"]
            .iter()
            .any(|prefix| self.0.starts_with(prefix))
    }
}

name! {
    /// An environment variable name, matching `[A-Za-z_][A-Za-z0-9_]*`.
    EnvVarName, NameKind::EnvVar
}

/// Writes `skill` as a harness with skill namespaces names it (section 3.1): `<namespace>:<name>`,
/// or the bare name for a skill without a namespace.
pub fn qualified_skill_name(namespace: Option<&Namespace>, skill: &SkillName) -> String {
    match namespace {
        Some(namespace) => format!("{namespace}:{skill}"),
        None => skill.to_string(),
    }
}

/// A skill named by its name, with its namespace when written `namespace:name`, the form every
/// listing of an agent's skills shows: an entry of `[base]`'s `exclude-skills` or of
/// `preload-skills`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillRef {
    /// The namespace, when the name is qualified.
    pub namespace: Option<Namespace>,
    /// The skill's name.
    pub name: SkillName,
}

impl SkillRef {
    /// Whether this names the skill `name` under `namespace`: a bare name matches the skill of
    /// that name, and a qualified one only the skill of that name under that namespace.
    pub fn matches(&self, name: &SkillName, namespace: Option<&Namespace>) -> bool {
        self.name == *name
            && self
                .namespace
                .as_ref()
                .is_none_or(|own| Some(own) == namespace)
    }
}

/// Reads `name` or `namespace:name`, each part checked as a name of its kind; a second `:`
/// leaves the skill's part invalid.
impl FromStr for SkillRef {
    type Err = NameError;

    fn from_str(text: &str) -> Result<Self, NameError> {
        Ok(match text.split_once(':') {
            Some((namespace, name)) => Self {
                namespace: Some(namespace.parse()?),
                name: name.parse()?,
            },
            None => Self {
                namespace: None,
                name: text.parse()?,
            },
        })
    }
}

/// Writes the name as it was written: `namespace:name` or `name`.
impl fmt::Display for SkillRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&qualified_skill_name(self.namespace.as_ref(), &self.name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_and_skill_names() {
        for (name, ok) in [
            ("a", true),
            ("0-9", true),
            (&"a".repeat(64), true),
            (&"a".repeat(65), false),
            ("", false),
            ("Bad", false),
            ("a--b", false),
            ("-a", false),
            ("a-", false),
            ("a_b", false),
            ("caf\u{E9}", false),
        ] {
            assert_eq!(name.parse::<AgentName>().is_ok(), ok, "agent {name:?}");
            assert_eq!(name.parse::<SkillName>().is_ok(), ok, "skill {name:?}");
        }
    }

    #[test]
    fn server_names() {
        for (name, ok) in [
            ("0x", true),
            ("my_server-2", true),
            ("a-", true),
            ("", false),
            ("-x", false),
            ("_x", false),
            ("A", false),
            ("a.b", false),
        ] {
            assert_eq!(name.parse::<ServerName>().is_ok(), ok, "{name:?}");
        }
    }

    #[test]
    fn reserved_server_names() {
        for (name, reserved) in [
            ("pandra-answer", true),
            ("pandra_answer", true),
            ("pandra-answer-5ab43a2c", true),
            ("pandra_answers", true),
            ("answer", false),
            ("pandra-answe", false),
            ("pandra", false),
            ("my-pandra-answer", false),
        ] {
            let name: ServerName = name.parse().expect("a server name");
            assert_eq!(name.is_reserved(), reserved, "{name:?}");
        }
    }

    #[test]
    fn env_var_names() {
        for (name, ok) in [
            ("A", true),
            ("_a", true),
            ("GITHUB_TOKEN", true),
            ("log_level2", true),
            ("", false),
            ("1A", false),
            ("A-B", false),
            ("A.B", false),
        ] {
            assert_eq!(name.parse::<EnvVarName>().is_ok(), ok, "{name:?}");
        }
    }

    #[test]
    fn namespaces() {
        for (name, ok) in [
            ("a", true),
            ("A.b_c-d", true),
            ("a--b", true),
            (&"a".repeat(64), true),
            ("", false),
            (&"a".repeat(65), false),
            ("-a", false),
            ("a.", false),
            ("a b", false),
            ("a:b", false),
            ("a/b", false),
            ("caf\u{E9}", false),
        ] {
            assert_eq!(name.parse::<Namespace>().is_ok(), ok, "{name:?}");
        }
    }

    #[test]
    fn qualified_skill_names() {
        let skill: SkillName = "brainstorming".parse().expect("skill name");
        let namespace: Namespace = "superpowers".parse().expect("namespace");
        assert_eq!(
            qualified_skill_name(Some(&namespace), &skill),
            "superpowers:brainstorming"
        );
        assert_eq!(qualified_skill_name(None, &skill), "brainstorming");
    }

    #[test]
    fn deserializing_validates_and_the_error_names_value_and_rule() {
        let err = serde_json::from_str::<ServerName>("\"-x\"").unwrap_err();
        assert_eq!(
            err.to_string(),
            "invalid MCP server name \"-x\": must match [a-z0-9][a-z0-9_-]*"
        );
        let name: ServerName = serde_json::from_str("\"github\"").unwrap();
        assert_eq!(serde_json::to_string(&name).unwrap(), "\"github\"");
    }
}
