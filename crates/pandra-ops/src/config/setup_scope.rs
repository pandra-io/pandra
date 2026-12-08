//! Which questions of `config setup` a fix asks (console.md, Fixing an agent): for each server an
//! agent's blockers name, the server's questions, and for each variable that is not set and not
//! secret, its value.

use std::collections::BTreeSet;

use pandra_protocol::{Issue, IssueCode};

/// Which questions a setup asks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetupScope {
    /// Every question: each server, each variable that is not secret, and the target.
    All,
    /// Only the questions of these servers and these variables, by their exact names; the target
    /// is not asked and stays as it is.
    Gaps {
        /// The MCP servers whose questions are asked.
        servers: BTreeSet<String>,
        /// The variables whose values are asked.
        variables: BTreeSet<String>,
    },
}

impl SetupScope {
    /// Whether it asks the questions of the server `name`.
    pub(crate) fn asks_server(&self, name: &str) -> bool {
        match self {
            Self::All => true,
            Self::Gaps { servers, .. } => servers.contains(name),
        }
    }

    /// Whether it asks the value of the variable `name`.
    pub(crate) fn asks_variable(&self, name: &str) -> bool {
        match self {
            Self::All => true,
            Self::Gaps { variables, .. } => variables.contains(name),
        }
    }
}

/// The gaps among `blockers` that a setup's questions fix: the server of an input that has no
/// value, a value refused, or a value that is not secret, and of a server that is not allowed or
/// changed since it was allowed; and each variable not set that is not secret. Every other
/// blocker, such as an approval or a server whose method cannot run here, adds nothing.
#[must_use]
pub fn setup_scope(blockers: &[Issue]) -> SetupScope {
    let mut servers = BTreeSet::new();
    let mut variables = BTreeSet::new();
    for blocker in blockers {
        let detail = |key: &str| {
            blocker
                .details
                .as_ref()
                .and_then(|details| details.get(key))
        };
        let text = |key: &str| {
            detail(key)
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        };
        match blocker.code {
            IssueCode::InputMissing
            | IssueCode::InputInvalid
            | IssueCode::InputNotSecret
            | IssueCode::McpServerNotAllowed
            | IssueCode::McpServerChanged => servers.extend(text("server")),
            IssueCode::EnvMissing
                if detail("secret").and_then(serde_json::Value::as_bool) != Some(true) =>
            {
                variables.extend(text("name"));
            }
            _ => {}
        }
    }
    SetupScope::Gaps { servers, variables }
}
