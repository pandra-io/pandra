//! The environment variable names an agent cannot declare, because Pandra removes them from or
//! sets them in the environment of every run. The child environment builder removes by the same
//! lists, so a declared name that passes here reaches the harness when the user sets it.

use std::fmt;

/// The prefix of the variables that carry the host's own value of a variable a harness adapter
/// replaces in every run: `PANDRA_HOST_<NAME>` holds what `<NAME>` was on the host, or nothing
/// when the host had none. A nested invocation reads its host from these, since its own
/// environment has the parent run's values.
pub const HOST_PREFIX: &str = "PANDRA_HOST_";

/// Name prefixes removed from the inherited environment, so that Pandra's secrets and the
/// harness-specific settings of the user's own sessions never leak into a run, and stale host
/// values are never inherited (the child environment builder sets them anew). `PANDRA_QUEST_*`
/// are the variables a quest sets for its own scripts, which an agent those scripts start must
/// not inherit. A harness's
/// allowlist keeps the few names under these prefixes that select a provider or a credential.
pub const REMOVED_PREFIXES: &[&str] = &[
    "PANDRA_SECRET_",
    MCP_ENV_PREFIX,
    HOST_PREFIX,
    "PANDRA_QUEST_",
    "CLAUDE_",
    "CODEX_",
    "PI_",
    "AGY_",
    "ANTIGRAVITY_",
];

/// The prefix of the variables that carry an MCP server's secret values into the harness's
/// environment, `PANDRA_MCP_S<n>`: a run sets its own, and a nested harness never inherits a
/// parent's.
pub const MCP_ENV_PREFIX: &str = "PANDRA_MCP_";

/// Names removed from the inherited environment: the marker of a Claude Code session, and the
/// variables Pandra sets itself for each run and its nested invocations (an inherited value would
/// be stale, and one a run does not get, such as the parent of a root run, must not be inherited).
pub const REMOVED_NAMES: &[&str] = &[
    "CLAUDECODE",
    "PANDRA_RUN_ID",
    "PANDRA_PARENT_RUN_ID",
    "PANDRA_AGENT",
    "PANDRA_AGENT_DIGEST",
    "PANDRA_HARNESS",
    "PANDRA_BIN",
    "PANDRA_CONFIG_FILE",
    "PANDRA_NO_CONFIG",
    "PANDRA_TUI_SOCKET",
    "PANDRA_GUILD_PROFILE",
];

/// The names an agent definition cannot declare under `[env]`: those Pandra removes or sets, those
/// the harness adapters set in every run, and every name under a removed prefix. The same list
/// serves `pandra build` and the preflight of a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReservedEnv {
    names: Vec<&'static str>,
}

impl ReservedEnv {
    /// The names Pandra itself removes or sets, before any adapter adds its own.
    #[must_use]
    pub fn pandra() -> Self {
        Self {
            names: REMOVED_NAMES.to_vec(),
        }
    }

    /// Adds the variables an adapter sets in every run of its harness.
    #[must_use]
    pub fn with_adapter_names(mut self, names: &[&'static str]) -> Self {
        self.names.extend_from_slice(names);
        self
    }

    /// Why an agent cannot declare `name`, or `None` when it may.
    #[must_use]
    pub fn reservation(&self, name: &str) -> Option<Reservation> {
        if self.names.contains(&name) {
            return Some(Reservation::Name);
        }
        REMOVED_PREFIXES
            .iter()
            .find(|prefix| name.starts_with(*prefix))
            .map(|prefix| Reservation::Prefix(prefix))
    }
}

/// Why a name is reserved. Displays as the reason that follows "is a reserved name: ".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reservation {
    /// Pandra or a harness adapter removes the variable from, or sets it in, every run.
    Name,
    /// Pandra filters the names under the prefix that a run inherits.
    Prefix(&'static str),
}

impl fmt::Display for Reservation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Name => f.write_str(
                "Pandra or the harness sets or removes this variable in every run, so a package cannot declare it",
            ),
            Self::Prefix(prefix) => write!(
                f,
                "Pandra filters the `{prefix}*` variables a run inherits, so a package cannot declare one"
            ),
        }
    }
}
