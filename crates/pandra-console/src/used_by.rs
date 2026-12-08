//! Which parts use a part of the configuration directly, as the commands' `USED BY` names them,
//! and the stored agents that reach it through each: the path from a secret, a target, or an MCP
//! configuration on to the agents.

#[cfg(test)]
mod tests;

use std::collections::BTreeSet;

use pandra_ops::{
    Context, OpError, agent_ls, agent_targets, config_mcp_ls, config_secret_ls, config_target_ls,
};
use pandra_protocol::{HarnessKind, Issue, ListedSecret, ListedTarget, ShownMcp, TargetSelection};

/// A part of the configuration, by its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PartRef {
    Target(String),
    Mcp(String),
    Secret(String),
    /// A harness, which its targets use.
    Harness(HarnessKind),
}

/// What the configuration's lists say, and each stored agent's selected target.
#[derive(Debug, Clone, Default)]
pub(crate) struct Lists {
    pub(crate) targets: Vec<ListedTarget>,
    pub(crate) mcp: Vec<ShownMcp>,
    pub(crate) secrets: Vec<ListedSecret>,
    /// Each stored agent's identity, once, with the target the file selects for it.
    pub(crate) agents: Vec<(String, Option<(String, TargetSelection)>)>,
    /// The warnings of `agent list`, such as a store record it left out.
    pub(crate) warnings: Vec<Issue>,
}

/// Reads the lists of `config target list`, `config mcp list`, and `config secret list`, and the
/// selected target of each agent of `agent list`, from one read of the configuration for all
/// of them.
pub(crate) async fn read_lists(cx: &Context) -> Result<Lists, OpError> {
    let targets = config_target_ls(cx).await?.targets;
    let mcp = config_mcp_ls(cx).await?.mcp_configurations;
    let secrets = config_secret_ls(cx).await?.secrets;
    let listed = agent_ls(cx, pandra_ops::ListScope::Held).await?;
    let mut identities: Vec<String> = listed.agents.into_iter().map(|entry| entry.agent).collect();
    // An identity holds one row per package; it is one agent.
    identities.dedup();
    let selected = agent_targets(cx, &identities)?;
    Ok(Lists {
        targets,
        mcp,
        secrets,
        agents: identities.into_iter().zip(selected).collect(),
        warnings: listed.warnings,
    })
}

/// A part that uses another directly, as `USED BY` names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum UserRef {
    Target(String),
    Mcp(String),
    /// The variables of the agent of this identity.
    Variables(String),
    /// An agent whose own setting names the part, by its identity.
    Agent(String),
    /// `defaults.target`.
    Default,
}

/// A part that uses another directly, with the stored agents that reach the other through it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DirectUser {
    pub(crate) user: UserRef,
    /// Each agent's identity, in the order the lists give them.
    pub(crate) agents: Vec<String>,
    /// Each stored agent that reaches it by following `defaults.target`, after `agents`.
    pub(crate) followers: Vec<String>,
    /// Each agent it names, as its user or among `agents`, by a local name or a remote identity
    /// that `agent list` does not list, such as one removed with its settings kept.
    pub(crate) missing: Vec<String>,
}

/// Each part that uses `part` directly, in the order `config secret list`'s and
/// `config target list`'s `USED BY` name them, with the stored agents that reach `part` through
/// it: a secret's targets and MCP configurations, each with its agents, and the variables of each
/// agent that names it; a target's agents whose own `target` names it, and the default, with the
/// stored agents that follow it; an MCP configuration's agents whose servers use it; a harness's
/// targets, each with its agents, in the file's order.
pub(crate) fn users_of(part: &PartRef, lists: &Lists) -> Vec<DirectUser> {
    let mut users = direct_users(part, lists);
    for user in &mut users {
        let own = match &user.user {
            UserRef::Agent(agent) | UserRef::Variables(agent) => Some(agent),
            _ => None,
        };
        user.missing = own
            .into_iter()
            .chain(&user.agents)
            .filter(|agent| !installed(lists, agent))
            .cloned()
            .collect();
    }
    users
}

/// Whether `agent`, a local name, a remote identity, or a project's directory, is one that
/// `agent list` lists, or a project, whose identity is its directory, which the store never
/// lists.
pub(crate) fn installed(lists: &Lists, agent: &str) -> bool {
    agent.starts_with('/') || lists.agents.iter().any(|(listed, _)| listed == agent)
}

/// Whether a change can try to read `agent`'s package, as allowing its server again reads it: an
/// agent `agent list` lists, or a local path not known to be gone. A path whose lookup fails is
/// kept, so the read that follows reports the failure before anything is written.
pub(crate) fn readable(lists: &Lists, agent: &str) -> bool {
    installed(lists, agent)
        && (!agent.starts_with('/') || std::path::Path::new(agent).try_exists().unwrap_or(true))
}

/// [`users_of`] before it marks the agents `agent list` does not list.
fn direct_users(part: &PartRef, lists: &Lists) -> Vec<DirectUser> {
    match part {
        PartRef::Harness(kind) => lists
            .targets
            .iter()
            .filter(|listed| listed.target.harness == *kind)
            .map(|listed| through_target(lists, &listed.target.name))
            .collect(),
        PartRef::Mcp(name) => mcp_agents(lists, name)
            .into_iter()
            .map(|agent| DirectUser {
                user: UserRef::Agent(agent),
                agents: Vec::new(),
                followers: Vec::new(),
                missing: Vec::new(),
            })
            .collect(),
        PartRef::Target(name) => target_users(lists, name),
        PartRef::Secret(name) => {
            let Some(secret) = lists
                .secrets
                .iter()
                .find(|listed| listed.secret.name == *name)
            else {
                return Vec::new();
            };
            secret
                .used_by
                .iter()
                .filter_map(|user| {
                    if let Some(mcp) = user.strip_prefix("mcp ") {
                        Some(DirectUser {
                            user: UserRef::Mcp(mcp.to_owned()),
                            agents: mcp_agents(lists, mcp),
                            followers: Vec::new(),
                            missing: Vec::new(),
                        })
                    } else if let Some(target) = user.strip_prefix("target ") {
                        Some(through_target(lists, target))
                    } else {
                        user.strip_prefix("agent ").map(|agent| DirectUser {
                            user: UserRef::Variables(agent.to_owned()),
                            agents: Vec::new(),
                            followers: Vec::new(),
                            missing: Vec::new(),
                        })
                    }
                })
                .collect()
        }
    }
}

/// The target `name` as a user of another part: its own agents, then those that follow it as the
/// default.
fn through_target(lists: &Lists, name: &str) -> DirectUser {
    let mut through = DirectUser {
        user: UserRef::Target(name.to_owned()),
        agents: Vec::new(),
        followers: Vec::new(),
        missing: Vec::new(),
    };
    for user in target_users(lists, name) {
        match user.user {
            UserRef::Agent(agent) => through.agents.push(agent),
            _ => through.followers.extend(user.followers),
        }
    }
    through
}

/// The agents a change of a part with `users` reaches, each once: every agent user and every
/// agent under a user, however many paths reach it.
pub(crate) fn reached_agents(users: &[DirectUser]) -> BTreeSet<String> {
    users
        .iter()
        .flat_map(|user| {
            let own = match &user.user {
                UserRef::Agent(agent) | UserRef::Variables(agent) => Some(agent.clone()),
                _ => None,
            };
            own.into_iter()
                .chain(user.agents.iter().cloned())
                .chain(user.followers.iter().cloned())
        })
        .collect()
}

/// The agents whose servers use the MCP configuration `name`, each once.
fn mcp_agents(lists: &Lists, name: &str) -> Vec<String> {
    let Some(shown) = lists.mcp.iter().find(|shown| shown.name == name) else {
        return Vec::new();
    };
    let mut agents: Vec<String> = Vec::new();
    // Each user is `<identity>:<server>`; an identity holds no colon after its host.
    for (agent, _) in shown
        .used_by
        .iter()
        .filter_map(|user| user.rsplit_once(':'))
    {
        if !agents.iter().any(|known| known == agent) {
            agents.push(agent.to_owned());
        }
    }
    agents
}

/// The users of the target `name`: the default first when it names the target, with each stored
/// agent that follows it, then each agent whose own `target` names it, as `config target list`
/// names them, a local project included.
fn target_users(lists: &Lists, name: &str) -> Vec<DirectUser> {
    let Some(listed) = lists
        .targets
        .iter()
        .find(|listed| listed.target.name == name)
    else {
        return Vec::new();
    };
    let following: Vec<String> = lists
        .agents
        .iter()
        .filter(|(_, selected)| {
            selected.as_ref().is_some_and(|(target, selection)| {
                target == name && *selection == TargetSelection::Default
            })
        })
        .map(|(agent, _)| agent.clone())
        .collect();
    let default = listed.default.then_some(DirectUser {
        user: UserRef::Default,
        agents: Vec::new(),
        followers: following,
        missing: Vec::new(),
    });
    // `default` comes first when the default names the target; an agent can be named so too.
    let own = listed
        .used_by
        .iter()
        .skip(usize::from(listed.default))
        .map(|agent| DirectUser {
            user: UserRef::Agent(agent.clone()),
            agents: Vec::new(),
            followers: Vec::new(),
            missing: Vec::new(),
        });
    default.into_iter().chain(own).collect()
}
