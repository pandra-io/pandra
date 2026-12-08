//! The lockfile's changes as the documents list them: each component's source in the definition
//! and in the previous lockfile, and its entry added, removed, or pinned again.

use pandra_package::Digest;
use pandra_project::{ComponentRef, LockedMcpServer, Lockfile, Pin, RegistryPin, Source};
use pandra_protocol::{ComponentChange, ComponentKind, ComponentUpdate};

use super::git_ref_text;

/// The source the definition declares for `component`.
pub(crate) fn component_source(
    definition: &pandra_project::Definition,
    component: &ComponentRef,
) -> Option<Source> {
    match component {
        ComponentRef::Skill { name } => definition
            .skills()
            .iter()
            .find(|skill| skill.name == *name)
            .map(|skill| skill.source.clone()),
        ComponentRef::Instructions { index } => {
            let entry = definition
                .instructions()
                .get(usize::try_from(*index).ok()?)?;
            match &entry.content {
                pandra_project::Content::Source(source) => Some(source.clone()),
                pandra_project::Content::Text(_) => None,
            }
        }
        ComponentRef::Prompt => match &definition.prompt()?.content {
            pandra_project::Content::Source(source) => Some(source.clone()),
            pandra_project::Content::Text(_) => None,
        },
        ComponentRef::McpServer { .. } | ComponentRef::Hook { .. } => None,
        ComponentRef::Plugin { name } => definition
            .plugins()
            .iter()
            .find(|plugin| plugin.name == *name)
            .map(|plugin| plugin.source.clone()),
        ComponentRef::Base => definition.base().map(|base| base.source.clone()),
    }
}

/// The source of the lockfile entry that held `before` for `component`.
pub(super) fn old_source<'l>(
    lockfile: Option<&'l Lockfile>,
    component: &ComponentRef,
    before: &Pin,
) -> Option<&'l Source> {
    let lockfile = lockfile?;
    match component {
        ComponentRef::Skill { .. } => lockfile
            .skills
            .iter()
            .find(|entry| entry.digest == before.digest)
            .map(|entry| &entry.source),
        ComponentRef::Instructions { .. } => lockfile
            .instructions
            .iter()
            .find(|entry| entry.digest == before.digest)
            .map(|entry| &entry.source),
        ComponentRef::Prompt => lockfile.prompt.as_ref().map(|entry| &entry.source),
        ComponentRef::McpServer { .. } | ComponentRef::Hook { .. } => None,
        ComponentRef::Plugin { name } => lockfile
            .plugins
            .iter()
            .find(|entry| entry.name == *name)
            .map(|entry| &entry.source),
        ComponentRef::Base => unreachable!("the base is pinned by its own entry"),
    }
}

/// The `[[mcp-server]]` entry `lockfile` has for the MCP server `component`; `None` for other
/// components.
pub(super) fn old_server<'l>(
    lockfile: Option<&'l Lockfile>,
    component: &ComponentRef,
) -> Option<&'l LockedMcpServer> {
    let ComponentRef::McpServer { name } = component else {
        return None;
    };
    lockfile?
        .mcp_servers
        .iter()
        .find(|entry| entry.name == *name)
}

/// The source and pin of the entry a dropped component had.
pub(super) fn old_entry<'l>(
    lockfile: Option<&'l Lockfile>,
    component: &ComponentRef,
) -> (Option<&'l Source>, Option<Pin>) {
    let Some(lockfile) = lockfile else {
        return (None, None);
    };
    let pin = |revision: &Option<String>, digest: Digest| Pin {
        revision: revision.as_deref().and_then(|hex| hex.parse().ok()),
        digest,
        registry: None,
    };
    match component {
        ComponentRef::Skill { name } => lockfile
            .skills
            .iter()
            .find(|entry| entry.name == *name)
            .map_or((None, None), |entry| {
                (
                    Some(&entry.source),
                    Some(pin(&entry.revision, entry.digest)),
                )
            }),
        ComponentRef::Instructions { index } => lockfile
            .instructions
            .iter()
            .find(|entry| entry.index == *index)
            .map_or((None, None), |entry| {
                (
                    Some(&entry.source),
                    Some(pin(&entry.revision, entry.digest)),
                )
            }),
        ComponentRef::Prompt => lockfile.prompt.as_ref().map_or((None, None), |entry| {
            (
                Some(&entry.source),
                Some(pin(&entry.revision, entry.digest)),
            )
        }),
        ComponentRef::McpServer { .. } => (
            None,
            old_server(Some(lockfile), component).map(|entry| Pin {
                revision: None,
                digest: entry.digest,
                registry: Some(RegistryPin {
                    version: entry.version.clone(),
                    method: entry.method.clone(),
                }),
            }),
        ),
        // A plugin's pin is its skills' digests, which no single pin holds.
        ComponentRef::Plugin { name } => (
            lockfile
                .plugins
                .iter()
                .find(|entry| entry.name == *name)
                .map(|entry| &entry.source),
            None,
        ),
        // A hook runs a file of the project, which no lockfile entry pins.
        ComponentRef::Hook { .. } => (None, None),
        ComponentRef::Base => unreachable!("the base is pinned by its own entry"),
    }
}

/// A component as the documents list it.
pub(crate) fn change(
    component: &ComponentRef,
    source: Option<&Source>,
    pin: Option<&Pin>,
) -> ComponentChange {
    let (kind, index) = kind_and_index(component);
    ComponentChange {
        component: kind,
        name: component_name(component),
        index,
        source: source.map_or_default(Source::shown),
        revision: pin
            .and_then(|pin| pin.revision.as_ref())
            .map(ToString::to_string),
        version: pin
            .and_then(|pin| pin.registry.as_ref())
            .map(|registry| registry.version.clone()),
        digest: pin.map(|pin| pin.digest),
        hook: None,
    }
}

/// The name the documents give a skill or an MCP server.
fn component_name(component: &ComponentRef) -> Option<String> {
    match component {
        ComponentRef::Skill { name } => Some(name.to_string()),
        ComponentRef::McpServer { name } => Some(name.to_string()),
        ComponentRef::Plugin { name } => Some(name.to_string()),
        ComponentRef::Instructions { .. }
        | ComponentRef::Prompt
        | ComponentRef::Base
        | ComponentRef::Hook { .. } => None,
    }
}

/// A component pinned again, as the documents list it.
pub(super) fn update(
    component: &ComponentRef,
    source: Option<&Source>,
    old_source: Option<&Source>,
    before: &Pin,
    pin: &Pin,
) -> ComponentUpdate {
    let (kind, index) = kind_and_index(component);
    ComponentUpdate {
        component: kind,
        name: component_name(component),
        index,
        source: source.map_or_default(Source::shown),
        old_source: old_source.or(source).map_or_default(Source::shown),
        old_ref: old_source.and_then(git_ref_text),
        new_ref: source.and_then(git_ref_text),
        old_version: None,
        new_version: None,
        old_method: None,
        new_method: None,
        old_revision: before.revision.as_ref().map(ToString::to_string),
        new_revision: pin.revision.as_ref().map(ToString::to_string),
        old_digest: Some(before.digest),
        new_digest: Some(pin.digest),
        hook: None,
    }
}

fn kind_and_index(component: &ComponentRef) -> (ComponentKind, Option<u32>) {
    match component {
        ComponentRef::Skill { .. } => (ComponentKind::Skill, None),
        ComponentRef::Instructions { index } => (ComponentKind::Instructions, Some(*index)),
        ComponentRef::Prompt => (ComponentKind::Prompt, None),
        ComponentRef::McpServer { .. } => (ComponentKind::McpServer, None),
        ComponentRef::Plugin { .. } => (ComponentKind::Plugin, None),
        ComponentRef::Base => (ComponentKind::Base, None),
        ComponentRef::Hook { .. } => (ComponentKind::Hook, None),
    }
}
