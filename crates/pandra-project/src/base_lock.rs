//! Planning what `pandra lock` does to the base, and what `pandra guild lock` does to a member.

use crate::definition::{Definition, Source};
use crate::lock_plan::{ComponentSelector, LockMode, re_resolved_by_upgrade};
use crate::lockfile::{LockedBase, Lockfile};
use crate::staleness::{ComponentRef, changed, same_component};

/// What locking does to the base.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BasePlan {
    /// The definition has no base, or a local one: the lockfile has no `[base]`.
    Absent,
    /// The entry stays, with the source as the definition spells it.
    Keep,
    /// The base is resolved.
    Resolve,
}

/// Whether locking resolves a source's tag or branch again although its entry matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SourceUpgrade {
    /// A matching entry stays.
    Keep,
    /// The source is resolved again, unless it is an OCI reference that names a digest.
    Upgrade,
}

/// Plans locking the base of `definition` against `lockfile`.
pub fn plan_base(
    definition: &Definition,
    lockfile: Option<&Lockfile>,
    mode: &LockMode,
) -> BasePlan {
    let Some(entry) = definition.base() else {
        return BasePlan::Absent;
    };
    let upgrade = match mode {
        LockMode::Upgrade(None | Some(ComponentSelector::Base)) => SourceUpgrade::Upgrade,
        LockMode::Sync | LockMode::Upgrade(Some(_)) => SourceUpgrade::Keep,
    };
    plan_source(
        &entry.source,
        lockfile.and_then(|lockfile| lockfile.base.as_ref()),
        upgrade,
    )
}

/// Plans locking `source`, a base or a guild's member, against its entry `locked`: a local source
/// has none, a matching entry stays unless `upgrade` resolves it again, and any other entry is
/// resolved.
pub(crate) fn plan_source(
    source: &Source,
    locked: Option<&LockedBase>,
    upgrade: SourceUpgrade,
) -> BasePlan {
    if !source.is_external() {
        return BasePlan::Absent;
    }
    let unchanged = locked
        .filter(|locked| same_component(source, &locked.source))
        .is_some_and(|locked| changed(ComponentRef::Base, source, &locked.source).is_none());
    // A reference that names a digest never moves, also when it is named.
    let upgrade = upgrade == SourceUpgrade::Upgrade && re_resolved_by_upgrade(source);
    if unchanged && !upgrade {
        BasePlan::Keep
    } else {
        BasePlan::Resolve
    }
}
