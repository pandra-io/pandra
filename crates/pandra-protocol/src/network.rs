//! The network of a VM run as the configuration, the command line, and the documents write it:
//! the preset of its rules and the ports it publishes.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// The destinations a VM run's rules start from, from the narrowest preset to the widest.
// Declared in that order, so that `Ord` compares what two presets allow.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "kebab-case")]
pub enum NetworkPreset {
    /// The model's origin and the login's endpoints.
    Strict,
    /// What the agent's own parts need: the model, and its MCP servers and their runners.
    #[default]
    Minimal,
    /// `minimal` and the common package registries, Debian's mirrors, and code hosts.
    Balanced,
    /// Every destination that is not local.
    Open,
}

impl NetworkPreset {
    /// Every preset, from the narrowest to the widest.
    pub const ALL: [Self; 4] = [Self::Strict, Self::Minimal, Self::Balanced, Self::Open];

    /// The name used in the configuration, on the command line, and in JSON.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Strict => "strict",
            Self::Minimal => "minimal",
            Self::Balanced => "balanced",
            Self::Open => "open",
        }
    }
}

impl fmt::Display for NetworkPreset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for NetworkPreset {
    type Err = ParseNetworkPresetError;

    fn from_str(s: &str) -> Result<Self, ParseNetworkPresetError> {
        Self::ALL
            .into_iter()
            .find(|preset| preset.as_str() == s)
            .ok_or(ParseNetworkPresetError)
    }
}

/// Text that is not the name of a preset; the message names no text, which a caller shows
/// escaped beside it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("expected strict, minimal, balanced, or open")]
pub struct ParseNetworkPresetError;

/// The network of a VM run as its start reports it: the preset and how many destinations its
/// rules list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionNetwork {
    /// The preset the rules start from.
    pub preset: NetworkPreset,
    /// How many destinations the rules list.
    pub destinations: u32,
}

/// A guest port published on the host's loopback, written `GUEST` or `HOST:GUEST`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PublishSpec {
    host_port: u16,
    guest_port: u16,
}

impl PublishSpec {
    /// The port on the host's `127.0.0.1`.
    pub const fn host_port(self) -> u16 {
        self.host_port
    }

    /// The port in the guest.
    pub const fn guest_port(self) -> u16 {
        self.guest_port
    }
}

impl fmt::Display for PublishSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.host_port, self.guest_port)
    }
}

impl FromStr for PublishSpec {
    type Err = ParsePublishError;

    fn from_str(s: &str) -> Result<Self, ParsePublishError> {
        let port = |text: &str| {
            // `u16::from_str` takes a leading `+`.
            if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(ParsePublishError);
            }
            match text.parse::<u16>() {
                Ok(0) | Err(_) => Err(ParsePublishError),
                Ok(port) => Ok(port),
            }
        };
        let (host_port, guest_port) = if let Some((host, guest)) = s.split_once(':') {
            (port(host)?, port(guest)?)
        } else {
            let guest = port(s)?;
            (guest, guest)
        };
        Ok(Self {
            host_port,
            guest_port,
        })
    }
}

impl TryFrom<String> for PublishSpec {
    type Error = ParsePublishError;

    fn try_from(text: String) -> Result<Self, ParsePublishError> {
        text.parse()
    }
}

impl From<PublishSpec> for String {
    fn from(spec: PublishSpec) -> Self {
        spec.to_string()
    }
}

#[cfg(feature = "schema")]
impl schemars::JsonSchema for PublishSpec {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "PublishSpec".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "description": "A published port: the host's port on 127.0.0.1 and the guest's, as HOST:GUEST",
            "type": "string",
            "pattern": "^[0-9]+:[0-9]+$"
        })
    }
}

/// Text that is not a published port; the message names no text, which a caller shows escaped
/// beside it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("expected GUEST_PORT or HOST_PORT:GUEST_PORT, each from 1 to 65535")]
pub struct ParsePublishError;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publish_specs_parse() {
        let accepted = [("3000", (3000, 3000)), ("8080:3000", (8080, 3000))];
        for (text, (host, guest)) in accepted {
            let spec: PublishSpec = text.parse().expect(text);
            assert_eq!(
                (spec.host_port(), spec.guest_port()),
                (host, guest),
                "{text}"
            );
        }
        let refused = [
            "", "0", "65536", "a:b", "+80", "80:", ":80", "1:2:3", "8080:0",
        ];
        for text in refused {
            assert_eq!(
                text.parse::<PublishSpec>(),
                Err(ParsePublishError),
                "{text:?}"
            );
        }
    }
}
