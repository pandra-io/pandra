//! What in the configuration file refers to each secret and each target, from one walk of the file:
//! the removals refuse from it, and the listings name the direct users from it.

use std::collections::HashMap;

use pandra_config::{Configuration, KeyPath, Located, ValueSpec};
use pandra_protocol::SecretName;

/// A part of the file that refers to a secret or a target, by the name the file keys it by.
///
/// The variants are in the order a listing names users: `Default` before the agents for a target,
/// and MCP configurations, then targets, then agents for a secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum UserPart<'a> {
    /// `defaults.target`.
    Default,
    /// `[mcp.NAME]`.
    Mcp(&'a str),
    /// `[targets.NAME]`.
    Target(&'a str),
    /// `[agents.IDENTITY]`.
    Agent(&'a str),
}

/// One key that names a secret or a target, with its line in the file. It borrows the file's names,
/// so the index holds no copy of them.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Reference<'a> {
    /// The part the key is in.
    pub(crate) part: UserPart<'a>,
    /// The key in the part: `env`, `inputs`, or `target`.
    field: &'static str,
    /// The variable or input under `field`, for a secret.
    variable: Option<&'a str>,
    /// The key's line.
    pub(crate) line: u32,
}

impl Reference<'_> {
    /// The key from the root of the file.
    pub(crate) fn key(&self) -> KeyPath {
        let (table, owner) = match self.part {
            UserPart::Default => return KeyPath::new(["defaults", "target"]),
            UserPart::Mcp(name) => ("mcp", name),
            UserPart::Target(name) => ("targets", name),
            UserPart::Agent(name) => ("agents", name),
        };
        KeyPath::new([table, owner, self.field].into_iter().chain(self.variable))
    }
}

/// Every reference to a secret or a target in one file.
#[derive(Debug, Default)]
pub(crate) struct References<'a> {
    secrets: HashMap<&'a SecretName, Vec<Reference<'a>>>,
    targets: HashMap<&'a str, Vec<Reference<'a>>>,
}

impl<'a> References<'a> {
    /// The references of `config`: for a secret, the `{ secret = }` values of `targets.*.env`,
    /// `agents.*.env`, and `mcp.*.inputs`, in that order; for a target, `defaults.target`, then
    /// each `agents.*.target`.
    pub(crate) fn of(config: &'a Configuration) -> Self {
        let mut references = Self::default();
        let targets = config.targets.iter().map(|(target, located)| {
            (UserPart::Target(target.as_str()), "env", &located.value.env)
        });
        let agents = config.agents.iter().map(|(identity, located)| {
            (
                UserPart::Agent(identity.as_str()),
                "env",
                &located.value.env,
            )
        });
        let mcp = config
            .mcp
            .iter()
            .map(|(mcp, located)| (UserPart::Mcp(mcp.as_str()), "inputs", &located.value.inputs));
        for (part, field, values) in targets.chain(agents).chain(mcp) {
            for (variable, spec) in values {
                if let ValueSpec::Secret { name: used, .. } = &spec.value {
                    references.secrets.entry(used).or_default().push(Reference {
                        part,
                        field,
                        variable: Some(variable.as_str()),
                        line: spec.at.line,
                    });
                }
            }
        }
        let mut target = |part: UserPart<'a>, used: &'a Option<Located<String>>| {
            if let Some(used) = used {
                references
                    .targets
                    .entry(used.value.as_str())
                    .or_default()
                    .push(Reference {
                        part,
                        field: "target",
                        variable: None,
                        line: used.at.line,
                    });
            }
        };
        target(UserPart::Default, &config.defaults.target);
        for (identity, agent) in &config.agents {
            target(UserPart::Agent(identity.as_str()), &agent.value.target);
        }
        references
    }

    /// The references to secret `name`.
    pub(crate) fn secret(&self, name: &SecretName) -> &[Reference<'a>] {
        self.secrets.get(name).map_or(&[], Vec::as_slice)
    }

    /// The references to target `name`.
    pub(crate) fn target(&self, name: &str) -> &[Reference<'a>] {
        self.targets.get(name).map_or(&[], Vec::as_slice)
    }
}

/// The parts `references` are in, each once, in the order a listing names them.
pub(crate) fn users<'a>(references: &[Reference<'a>]) -> Vec<UserPart<'a>> {
    let mut parts: Vec<UserPart<'a>> = references.iter().map(|reference| reference.part).collect();
    parts.sort();
    parts.dedup();
    parts
}

/// The users of a secret as `config secret list` names them: `mcp NAME`, `target NAME`, and
/// `agent IDENTITY`.
pub(crate) fn secret_used_by(references: &[Reference<'_>]) -> Vec<String> {
    users(references)
        .into_iter()
        .map(|part| match part {
            UserPart::Mcp(name) => format!("mcp {name}"),
            UserPart::Target(name) => format!("target {name}"),
            UserPart::Agent(identity) => format!("agent {identity}"),
            UserPart::Default => "default".to_owned(),
        })
        .collect()
}

/// The users of a target as `config target list` names them: `default`, then each agent's
/// identity.
pub(crate) fn target_used_by(references: &[Reference<'_>]) -> Vec<String> {
    users(references)
        .into_iter()
        .map(|part| match part {
            UserPart::Default => "default".to_owned(),
            UserPart::Mcp(name) | UserPart::Target(name) | UserPart::Agent(name) => name.to_owned(),
        })
        .collect()
}
