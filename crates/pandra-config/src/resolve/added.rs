//! The sources of the Pandra-level instructions and skills a run gets, and the skills it preloads.

use pandra_package::{AgentName, SkillRef};
use pandra_protocol::AddedSource;

use super::{Resolved, RunInputs, SetBy, agent_origin};
use crate::{AgentSettings, Configuration, Defaults, Located};

/// A guild member's `preload-skills`, where the guild file writes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberPreload {
    /// The member.
    pub member: AgentName,
    /// The entries as written, at the key's line.
    pub skills: Located<Vec<SkillRef>>,
}

/// The sources of the added instructions: `--instruction-sources`, else the agent's key, else
/// `[defaults]`, else none.
pub(super) fn instruction_sources(
    config: Option<&Configuration>,
    request: &RunInputs<'_>,
) -> Resolved<Vec<AddedSource>> {
    sources(
        config,
        request,
        request
            .instruction_sources
            .map(|flag| (flag, "--instruction-sources")),
        |agent| agent.instruction_sources.as_ref(),
        None,
        |defaults| defaults.instruction_sources.as_ref(),
    )
}

/// The sources of the added skills, chosen as [`instruction_sources`] chooses its list.
pub(super) fn skill_sources(
    config: Option<&Configuration>,
    request: &RunInputs<'_>,
) -> Resolved<Vec<AddedSource>> {
    sources(
        config,
        request,
        request.skill_sources.map(|flag| (flag, "--skill-sources")),
        |agent| agent.skill_sources.as_ref(),
        None,
        |defaults| defaults.skill_sources.as_ref(),
    )
}

/// The skills the run preloads: the agent's key, else the guild member's, else `[defaults]`, else
/// none. No flag names them.
pub(super) fn preload_skills(
    config: Option<&Configuration>,
    request: &RunInputs<'_>,
) -> Resolved<Vec<SkillRef>> {
    let member = request.member_preload.map(|member| {
        Resolved::new(
            member.skills.value.clone(),
            SetBy::Member {
                key: format!("members.{}.preload-skills", member.member),
                at: member.skills.at.clone(),
            },
        )
    });
    sources(
        config,
        request,
        None,
        |agent| agent.preload_skills.as_ref(),
        member,
        |defaults| defaults.preload_skills.as_ref(),
    )
}

/// The first list among `flag`, the agent's key, `member`, and `[defaults]`, else none.
fn sources<T: Clone>(
    config: Option<&Configuration>,
    request: &RunInputs<'_>,
    flag: Option<(&[T], &'static str)>,
    agent_key: fn(&AgentSettings) -> Option<&Located<Vec<T>>>,
    member: Option<Resolved<Vec<T>>>,
    defaults_key: fn(&Defaults) -> Option<&Located<Vec<T>>>,
) -> Resolved<Vec<T>> {
    if let Some((value, name)) = flag {
        return Resolved::new(value.to_vec(), SetBy::Flag(name));
    }
    let agent = config
        .and_then(|config| config.agent(request.identity))
        .and_then(|agent| agent_key(&agent.value));
    if let Some(list) = agent {
        return Resolved::new(list.value.clone(), agent_origin(request.identity, &list.at));
    }
    if let Some(member) = member {
        return member;
    }
    if let Some(list) = config.and_then(|config| defaults_key(&config.defaults)) {
        return Resolved::new(list.value.clone(), SetBy::Defaults(list.at.clone()));
    }
    Resolved::new(Vec::new(), SetBy::Default)
}
