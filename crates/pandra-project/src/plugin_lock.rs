//! Planning the `[[plugin]]` entries: a plugin's pin is a list of skills and not one digest, so
//! plugins are planned by these functions rather than with the other components.

use pandra_package::Namespace;

use crate::definition::{Definition, PluginEntry};
use crate::lock_plan::{LockMode, re_resolved_by_upgrade, select_components};
use crate::lockfile::{LockedPlugin, Lockfile};
use crate::staleness::{ComponentRef, changed, same_component};

/// What locking does to each external plugin of the definition and each `[[plugin]]` entry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PluginPlan {
    /// The plugins whose entries stay.
    pub keep: Vec<Namespace>,
    /// The plugins to resolve.
    pub resolve: Vec<PluginToResolve>,
    /// The entries no plugin matches any more.
    pub dropped: Vec<Namespace>,
}

/// A plugin to resolve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginToResolve {
    /// The plugin's table.
    pub entry: PluginEntry,
    /// The entry it had, when it had one.
    pub previous: Option<LockedPlugin>,
}

/// Plans locking the external plugins of `definition` against `lockfile`: an entry with the
/// same name, repository or download, path, and ref or checksum stays; `LockMode::Upgrade`
/// resolves again the plugin its selector names, or without a selector every plugin whose
/// source can move.
pub fn plan_plugins(
    definition: &Definition,
    lockfile: Option<&Lockfile>,
    mode: &LockMode,
) -> PluginPlan {
    let locked = lockfile.map_or(&[][..], |lockfile| lockfile.plugins.as_slice());
    let mut plan = PluginPlan::default();
    let external: Vec<&PluginEntry> = definition
        .plugins()
        .iter()
        .filter(|plugin| plugin.source.is_external())
        .collect();
    // The selector picks the plugin as `plan_lock` reads it, so a plugin named by its key
    // without `--plugin` is upgraded too; `plan_lock` reports a selector that picks nothing.
    let selected = match mode {
        LockMode::Upgrade(Some(selector)) => {
            select_components(definition, selector).unwrap_or_default()
        }
        LockMode::Sync | LockMode::Upgrade(None) => Vec::new(),
    };
    for entry in &external {
        let matching = locked.iter().find(|locked| {
            locked.name == entry.name && same_component(&entry.source, &locked.source)
        });
        let component = ComponentRef::Plugin {
            name: entry.name.clone(),
        };
        let upgrade = match mode {
            LockMode::Upgrade(None) => re_resolved_by_upgrade(&entry.source),
            LockMode::Upgrade(Some(_)) => selected.contains(&component),
            LockMode::Sync => false,
        };
        let unchanged = matching
            .is_some_and(|locked| changed(component, &entry.source, &locked.source).is_none());
        if unchanged && !upgrade {
            plan.keep.push(entry.name.clone());
        } else {
            plan.resolve.push(PluginToResolve {
                entry: (*entry).clone(),
                previous: matching.cloned(),
            });
        }
    }
    for entry in locked {
        let kept = external.iter().any(|plugin| {
            plugin.name == entry.name && same_component(&plugin.source, &entry.source)
        });
        if !kept {
            plan.dropped.push(entry.name.clone());
        }
    }
    plan
}

/// The `[[plugin]]` entries `plan` and `resolved` give: for each external plugin of
/// `definition`, in file order, its entry from `resolved`, else the kept one with the source
/// as the definition spells it.
pub fn apply_plugins(
    definition: &Definition,
    lockfile: Option<&Lockfile>,
    plan: &PluginPlan,
    mut resolved: Vec<LockedPlugin>,
) -> Vec<LockedPlugin> {
    let mut written = Vec::new();
    for entry in definition.plugins() {
        if !entry.source.is_external() {
            continue;
        }
        if let Some(i) = resolved.iter().position(|locked| locked.name == entry.name) {
            written.push(resolved.swap_remove(i));
        } else if plan.keep.contains(&entry.name)
            && let Some(kept) = lockfile
                .into_iter()
                .flat_map(|lockfile| &lockfile.plugins)
                .find(|locked| {
                    locked.name == entry.name && same_component(&entry.source, &locked.source)
                })
        {
            written.push(LockedPlugin {
                source: entry.source.clone(),
                ..kept.clone()
            });
        }
    }
    written
}
