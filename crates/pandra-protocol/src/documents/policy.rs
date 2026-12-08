//! What `pandra policy` prints, and what a run's owner answers to the policy methods of its control
//! socket.

use serde::{Deserialize, Serialize};

use super::{NetworkSection, RefusedDestination};
use crate::{Issue, RunId, SessionId};

/// What `pandra policy list`, `policy allow host`, and `policy network-preset` print with `--json`: what
/// a session's VM may reach and what its run refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = PolicyDocument::example()))]
pub struct PolicyDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The session the command named.
    pub session_id: SessionId,
    /// The run that uses the session's VM now; `null` when none does.
    pub run_id: Option<RunId>,
    /// The network rules in effect, or, for a session that is not running, those a resume would
    /// start with; `null` for `policy allow host` on a session that is not running.
    pub network: Option<NetworkSection>,
    /// The destinations of `network` left out so that a run's answer fits one control message.
    pub destinations_beyond_limit: u64,
    /// What the session's run refused; empty for a session that is not running.
    pub refused: PolicyRefused,
    /// Where `--save` kept the destinations; `null` without it.
    pub saved: Option<SavedPolicy>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// The destinations a session's run refused.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PolicyRefused {
    /// Each refused destination once, in the order refused.
    pub destinations: Vec<RefusedDestination>,
    /// The refusals not listed: past what the run keeps, or left out to fit one control message.
    pub refused_beyond_limit: u64,
}

/// Where `--save` kept the approved destinations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SavedPolicy {
    /// The configuration file.
    pub file: String,
    /// The table, such as `agents."ghcr.io/acme/reviewer".policy`.
    pub table: String,
}

#[cfg(feature = "schema")]
impl PolicyDocument {
    fn example() -> Self {
        use super::{NetworkDestination, parsed};
        let destination = |destination: &str, source: &str| NetworkDestination {
            destination: destination.to_owned(),
            source: source.to_owned(),
            origin: None,
        };
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            session_id: parsed("9f2c4e1a7b3d5c6e8f90a1b2c3d4e5f6"),
            run_id: Some(parsed("4b1d0e9a2c7f5b6e8d3c1a0f9e8d7c6b")),
            network: Some(NetworkSection {
                preset: crate::NetworkPreset::Minimal,
                destinations: vec![
                    destination("api.anthropic.com:443", "model"),
                    destination("example.com:443", "approved for the session"),
                ],
                publish: Vec::new(),
            }),
            destinations_beyond_limit: 0,
            refused: PolicyRefused {
                destinations: vec![RefusedDestination {
                    host: "registry.npmjs.org".to_owned(),
                    port: Some(443),
                    allow_command: Some(
                        "pandra policy allow host 9f2c4e1a7b3d registry.npmjs.org".to_owned(),
                    ),
                }],
                refused_beyond_limit: 0,
            },
            saved: None,
            warnings: Vec::new(),
        }
    }
}
