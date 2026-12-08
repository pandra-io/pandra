//! The session vocabulary: session and run identifiers, session names, selectors, states, and the
//! small enums and counters that session records and documents share.

use std::fmt;
use std::str::FromStr;

use pandra_package::{Untrusted, decode_lower_hex, is_lower_hex, to_lower_hex};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The length of an identifier written as hexadecimal digits.
const ID_HEX_LEN: usize = 32;

/// The number of hexadecimal digits of an identifier's short form.
const SHORT_LEN: usize = 12;

/// The shortest prefix of a session identifier that a selector accepts.
const MIN_PREFIX_LEN: usize = 4;

/// The longest session name.
const MAX_NAME_LEN: usize = 64;

/// Text that is not an identifier: 32 lowercase hexadecimal digits.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("\"{}\" is not an ID: expected 32 lowercase hexadecimal digits", Untrusted(.text))]
pub struct SessionIdError {
    /// The rejected text.
    pub text: String,
}

/// Sets the version-4 and variant bits of random bytes.
fn with_uuid_bits(mut bytes: [u8; 16]) -> [u8; 16] {
    bytes[6] = bytes[6] & 0x0f | 0x40;
    bytes[8] = bytes[8] & 0x3f | 0x80;
    bytes
}

macro_rules! identifier {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name([u8; 16]);

        impl $name {
            /// Makes an identifier from 16 random bytes, setting the version-4 and variant bits.
            pub fn from_random_bytes(bytes: [u8; 16]) -> Self {
                Self(with_uuid_bits(bytes))
            }

            /// Returns the first 12 hexadecimal digits, which listings show.
            pub fn short(&self) -> String {
                to_lower_hex(&self.0)[..SHORT_LEN].to_owned()
            }

            /// Returns the identifier in the 8-4-4-4-12 form of a UUID.
            pub fn as_uuid(&self) -> String {
                let hex = to_lower_hex(&self.0);
                format!(
                    "{}-{}-{}-{}-{}",
                    &hex[..8],
                    &hex[8..12],
                    &hex[12..16],
                    &hex[16..20],
                    &hex[20..]
                )
            }
        }

        impl FromStr for $name {
            type Err = SessionIdError;

            /// Reads 32 lowercase hexadecimal digits. The version bits are not required, so
            /// identifiers written by other tools and the specification's examples parse.
            fn from_str(s: &str) -> Result<Self, SessionIdError> {
                decode_lower_hex(s).map(Self).ok_or_else(|| SessionIdError {
                    text: s.to_owned(),
                })
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&to_lower_hex(&self.0))
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.collect_str(self)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let text = String::deserialize(deserializer)?;
                text.parse().map_err(serde::de::Error::custom)
            }
        }

        #[cfg(feature = "schema")]
        impl schemars::JsonSchema for $name {
            fn inline_schema() -> bool {
                true
            }

            fn schema_name() -> std::borrow::Cow<'static, str> {
                stringify!($name).into()
            }

            fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
                schemars::json_schema!({ "type": "string", "pattern": "^[0-9a-f]{32}$" })
            }
        }
    };
}

identifier! {
    /// The identifier of a session: 128 random bits written as 32 lowercase hexadecimal digits.
    SessionId
}

identifier! {
    /// The identifier of a run, in the same form as a [`SessionId`].
    RunId
}

identifier! {
    /// The identifier of one carrying-out of a quest, in the same form as a [`SessionId`].
    QuestId
}

identifier! {
    /// The identifier of one prompt handed to a harness.
    ///
    /// The operation allocates it from random bytes and passes it to the codec's `submit`, so
    /// codecs draw no randomness. It has the version and variant bits of a random UUID, because
    /// Claude Code takes it as a message's `uuid`. It displays as 32 lowercase hexadecimal digits.
    SubmissionId
}

/// Text that is not a session name.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SessionNameError {
    /// The name is empty or longer than 64 characters.
    #[error("a session name has 1 to 64 characters, not {length}")]
    Length {
        /// The number of characters given.
        length: usize,
    },
    /// The name has a character outside `[a-z0-9_.-]`, or starts with `_`, `.`, or `-`.
    #[error("\"{}\" is not a session name: use [a-z0-9][a-z0-9_.-]*", Untrusted(.text))]
    Grammar {
        /// The rejected text.
        text: String,
    },
}

/// The user-chosen name of a session, which selectors accept in place of an ID.
///
/// It is 1 to 64 characters of `[a-z0-9][a-z0-9_.-]*`. A name may also read as an ID prefix,
/// such as `cafe`; a selector then takes the name first ([`SessionSelector::NameOrPrefix`]).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionName(String);

impl SessionName {
    /// Checks `name` against the grammar.
    ///
    /// # Errors
    ///
    /// Returns a [`SessionNameError`] saying which rule `name` breaks.
    pub fn try_new(name: &str) -> Result<Self, SessionNameError> {
        let length = name.chars().count();
        if !(1..=MAX_NAME_LEN).contains(&length) {
            return Err(SessionNameError::Length { length });
        }
        let bytes = name.as_bytes();
        let allowed = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.-".contains(&b);
        let starts_well = bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit();
        if !starts_well || !bytes.iter().copied().all(allowed) {
            return Err(SessionNameError::Grammar {
                text: name.to_owned(),
            });
        }
        Ok(Self(name.to_owned()))
    }

    /// Returns the name as a string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for SessionName {
    type Err = SessionNameError;

    fn from_str(s: &str) -> Result<Self, SessionNameError> {
        Self::try_new(s)
    }
}

impl fmt::Display for SessionName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for SessionName {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for SessionName {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::try_new(&text).map_err(serde::de::Error::custom)
    }
}

/// The grammar of a name.
#[cfg(feature = "schema")]
impl schemars::JsonSchema for SessionName {
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> std::borrow::Cow<'static, str> {
        "SessionName".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "pattern": "^[a-z0-9][a-z0-9_.-]*$",
            "maxLength": MAX_NAME_LEN,
        })
    }
}

/// Text that selects no session because it is neither an ID, an ID prefix, nor a name.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("\"{}\" is not a session ID, an ID prefix of 4 or more digits, or a session name", Untrusted(.text))]
pub struct SessionSelectorError {
    /// The rejected text, as given.
    pub text: String,
}

/// How a command names the session it acts on.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SessionSelector {
    /// The full ID.
    Id(SessionId),
    /// A session name that is not an ID prefix.
    Name(SessionName),
    /// 4 to 31 hexadecimal digits: the session with this name when there is one, else the
    /// session whose ID starts with them, as Docker resolves a container.
    NameOrPrefix(SessionName),
}

impl SessionSelector {
    /// Reads a selector. The input is lowercased (ASCII only) first; 32 hexadecimal digits are an
    /// [`Id`](Self::Id), 4 to 31 are a [`NameOrPrefix`](Self::NameOrPrefix), and anything else
    /// must be a name.
    ///
    /// # Errors
    ///
    /// Returns a [`SessionSelectorError`] when the input is none of the three.
    pub fn parse(input: &str) -> Result<Self, SessionSelectorError> {
        let lowered = input.to_ascii_lowercase();
        let hex = is_lower_hex(&lowered, lowered.len());
        if let Ok(id) = lowered.parse() {
            return Ok(Self::Id(id));
        }
        let prefix = hex && (MIN_PREFIX_LEN..ID_HEX_LEN).contains(&lowered.len());
        SessionName::try_new(&lowered)
            .map(if prefix {
                Self::NameOrPrefix
            } else {
                Self::Name
            })
            .map_err(|_| SessionSelectorError {
                text: input.to_owned(),
            })
    }
}

/// Where a session is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    /// The record exists and the first run is starting.
    Creating,
    /// A run is working on a prompt.
    Active,
    /// No run is working; the session can be resumed.
    Idle,
    /// The session cannot be used, such as when its owner died without a trace.
    Unavailable,
    /// The session is being removed.
    Removing,
}

/// How a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// The harness finished the work.
    Completed,
    /// The harness or Pandra failed.
    Failed,
    /// The run was interrupted.
    Interrupted,
}

impl Outcome {
    /// Returns the outcome's name, as JSON writes it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
        }
    }
}

/// How a person or agent talks to the harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum InteractionMode {
    /// Without the harness's interface: the run sends its prompt and ends with the answer.
    Headless,
    /// The harness's terminal interface.
    Tui,
    /// The Agent Client Protocol.
    Acp,
}

impl InteractionMode {
    /// Returns the mode's name, as JSON writes it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Headless => "headless",
            Self::Tui => "tui",
            Self::Acp => "acp",
        }
    }
}

/// Where a run's harness runs: on the host as the user, or in a microVM of the run's own.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Backend {
    /// On the host, as the user.
    #[default]
    Host,
    /// In a Linux microVM.
    Vm,
}

impl Backend {
    /// Every backend, in the order the configuration lists them.
    pub const ALL: [Self; 2] = [Self::Host, Self::Vm];

    /// Returns the name used in the configuration, on the command line, and in JSON.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Vm => "vm",
        }
    }
}

impl fmt::Display for Backend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Backend {
    type Err = ParseBackendError;

    fn from_str(s: &str) -> Result<Self, ParseBackendError> {
        Self::ALL
            .into_iter()
            .find(|backend| backend.as_str() == s)
            .ok_or(ParseBackendError)
    }
}

/// Text that is not the name of a backend; the message names no text, which a caller shows
/// escaped beside it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("expected host or vm")]
pub struct ParseBackendError;

/// What a run used. A figure the harness did not report is `null`, never zero.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Usage {
    /// Tokens sent to the model.
    pub input_tokens: Option<u64>,
    /// Tokens the model wrote.
    pub output_tokens: Option<u64>,
    /// Input tokens served from the model's cache.
    pub cached_input_tokens: Option<u64>,
    /// The cost in US dollars.
    pub cost_usd: Option<f64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_text() {
        let rows: [(&str, Option<Backend>); 4] = [
            ("host", Some(Backend::Host)),
            ("vm", Some(Backend::Vm)),
            ("VM", None),
            ("", None),
        ];
        for (text, expected) in rows {
            assert_eq!(text.parse::<Backend>().ok(), expected, "{text:?}");
            if let Some(backend) = expected {
                assert_eq!(backend.to_string(), text);
                assert_eq!(
                    serde_json::to_value(backend).expect("serializes"),
                    serde_json::json!(text)
                );
            }
        }
        assert_eq!(
            "docker"
                .parse::<Backend>()
                .map_err(|error| error.to_string()),
            Err("expected host or vm".to_owned())
        );
        assert_eq!(Backend::default(), Backend::Host);
    }
}
