//! Whether each side of a save allows an agent's server to receive its configuration, decided as
//! a run decides it, for the servers whose assignment, record, or configuration the save changes.

use std::collections::BTreeMap;

use pandra_config::{AllowedServer, Configuration, McpConfiguration};
use pandra_protocol::{ErrorCode, Reference};
use pandra_state::Store;

use crate::config::agent_package::{AgentPackage, agent_package_in};
use crate::config::change::Staged;
use crate::config::mcp::{StagedMcp, same_values, stage_mcp_of};
use crate::{Context, OpError};

/// Whether a server is allowed before a save and after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Allowance {
    pub(crate) before: bool,
    pub(crate) after: bool,
}

/// What a side of a save holds for an agent's server: the configuration assigned to it, by name
/// and as defined, and its record.
type Held<'a> = (
    Option<&'a str>,
    Option<&'a McpConfiguration>,
    Option<&'a AllowedServer>,
);

/// Whether `identity` is a local name the store no longer holds, which a lookup by reference
/// would take as an installed agent's short name, another agent's.
///
/// # Errors
///
/// An error of reading the store's names.
fn names_nothing(cx: &Context, identity: &str) -> Result<bool, OpError> {
    Ok(match Reference::parse(identity) {
        Ok(Reference::LocalName(name)) => Store::read_only(cx.dirs()).names()?.get(&name).is_none(),
        _ => false,
    })
}

/// What `config` holds for the server `server` of the agent whose identity reads `identity`.
fn held<'a>(config: &'a Configuration, identity: &str, server: &str) -> Held<'a> {
    let name = config
        .agents
        .get(identity)
        .and_then(|agent| agent.value.mcp.get(server))
        .map(|name| name.value.as_str());
    let configuration = name
        .and_then(|name| config.mcp.get(name))
        .map(|configuration| &configuration.value);
    let record = config
        .allowed_servers
        .get(identity)
        .and_then(|records| records.get(server))
        .map(|record| &record.value);
    (name, configuration, record)
}

/// Each agent's server, by identity and server, assigned or with a record on either side, whose
/// assignment, record, or assigned configuration's values differ between `before` and `after`.
fn changed(before: &Configuration, after: &Configuration) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    for config in [before, after] {
        for (identity, agent) in &config.agents {
            pairs.extend(
                agent
                    .value
                    .mcp
                    .keys()
                    .map(|server| (identity.clone(), server.clone())),
            );
        }
        for (identity, records) in &config.allowed_servers {
            pairs.extend(
                records
                    .keys()
                    .map(|server| (identity.clone(), server.clone())),
            );
        }
    }
    pairs.sort();
    pairs.dedup();
    pairs.retain(|(identity, server)| {
        !same_held(
            held(before, identity, server),
            held(after, identity, server),
        )
    });
    pairs
}

/// Whether two sides hold the same for a server: the same assignment and record, and a
/// configuration with the same values wherever the file writes it, since an edit elsewhere in the
/// file moves its lines.
fn same_held(
    (name, configuration, record): Held<'_>,
    (other_name, other, other_record): Held<'_>,
) -> bool {
    let same_configuration = match (configuration, other) {
        (Some(one), Some(other)) => same_values(one, other),
        (one, other) => one.is_none() && other.is_none(),
    };
    name == other_name && record == other_record && same_configuration
}

/// For each agent's server whose assignment, record, or assigned configuration differs between
/// `before` and `after`, whether each side allows it, as a run decides it: a side with an
/// assignment allows it when `config mcp use` accepts the configuration there and the side's
/// record matches what the server would receive; a side with a record and no assignment allows
/// it. The server's package comes from the change in `staged` that stages it, or else from the
/// agent's package, read once for the planning context and charged with every other to one
/// budget. An agent that `agent list` does not hold, or whose package no longer declares the
/// server, has no allowance here.
///
/// # Errors
///
/// `package_too_large`, naming the agent, once the packages read pass the budget, and any other
/// error of reading an agent's package.
pub(crate) async fn allowances(
    cx: &Context,
    before: &Configuration,
    after: &Configuration,
    staged: &[Staged],
) -> Result<BTreeMap<(String, String), Allowance>, OpError> {
    let planning = cx.for_planning();
    let mut budget = cx.read_budget();
    let mut packages: BTreeMap<String, Option<AgentPackage>> = BTreeMap::new();
    let mut allowances = BTreeMap::new();
    for (identity, server) in changed(before, after) {
        let given = staged.iter().find_map(|staged| match staged {
            Staged::Mcp(mcp) if mcp.stages(&identity, &server) => Some(mcp),
            _ => None,
        });
        let read;
        let mcp: &StagedMcp = if let Some(mcp) = given {
            mcp
        } else {
            if !packages.contains_key(&identity) {
                let package = if names_nothing(cx, &identity)? {
                    None
                } else {
                    match agent_package_in(&planning, &identity, &mut budget).await {
                        Ok(package) => Some(package),
                        Err(error) if error.code() == ErrorCode::AgentNotFound => None,
                        Err(error) => return Err(error),
                    }
                };
                packages.insert(identity.clone(), package);
            }
            let Some(Some(package)) = packages.get(&identity) else {
                continue;
            };
            read = match stage_mcp_of(
                (&package.identity, &package.manifest, package.code),
                &server,
            ) {
                Ok(mcp) => mcp,
                Err(error) if error.code() == ErrorCode::McpServerUnknown => continue,
                Err(error) => return Err(error),
            };
            &read
        };
        let side = |config: &Configuration| match held(config, &identity, &server) {
            (Some(name), Some(configuration), record) => {
                mcp.allowed_in(cx, config, name, configuration, record)
            }
            (Some(_), None, _) => false,
            (None, _, record) => record.is_some(),
        };
        allowances.insert(
            (identity.clone(), server.clone()),
            Allowance {
                before: side(before),
                after: side(after),
            },
        );
    }
    Ok(allowances)
}
