//! The network policy of a run, from `[policy]` and the agent's `policy` table.

use pandra_net::Destination;
use pandra_protocol::NetworkPreset;

use super::{Resolved, SetBy, agent_origin};
use crate::{Configuration, Policy};

/// The policy the configuration gives a run of one agent.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PolicySettings {
    /// The preset: the agent's table's over `[policy]`'s; `None` when neither sets one.
    pub network: Option<Resolved<NetworkPreset>>,
    /// The destinations of `[policy]`, then of the agent's table, each with its table.
    pub allow_hosts: Vec<Resolved<Destination>>,
}

impl PolicySettings {
    /// Merges `[policy]` and the agent's table, given with the agent's identity.
    #[must_use]
    pub fn merged(common: &Policy, agent: Option<(&str, &Policy)>) -> Self {
        let network = agent
            .and_then(|(identity, policy)| {
                let network = policy.network.as_ref()?;
                Some(Resolved::new(
                    network.value,
                    agent_origin(identity, &network.at),
                ))
            })
            .or_else(|| {
                common
                    .network
                    .as_ref()
                    .map(|network| Resolved::new(network.value, SetBy::File(network.at.clone())))
            });
        let common_hosts = common
            .allow_hosts
            .iter()
            .map(|host| Resolved::new(host.value.clone(), SetBy::File(host.at.clone())));
        let agent_hosts = agent.into_iter().flat_map(|(identity, policy)| {
            policy.allow_hosts.iter().map(move |host| {
                Resolved::new(host.value.clone(), agent_origin(identity, &host.at))
            })
        });
        Self {
            network,
            allow_hosts: common_hosts.chain(agent_hosts).collect(),
        }
    }

    /// Whether a policy is configured: a preset is set, or a list has an entry.
    #[must_use]
    pub fn is_configured(&self) -> bool {
        self.network.is_some() || !self.allow_hosts.is_empty()
    }
}

/// The policy of a run of the agent `identity`.
pub(super) fn policy_settings(config: Option<&Configuration>, identity: &str) -> PolicySettings {
    config.map_or_default(|config| {
        let agent = config
            .agent(identity)
            .map(|agent| (identity, &agent.value.policy));
        PolicySettings::merged(&config.policy, agent)
    })
}
