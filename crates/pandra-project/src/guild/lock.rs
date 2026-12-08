//! The guild's lockfile, `pandra-guild.lock`: one pin per remote member, compared with the guild
//! file as `pandra.lock`'s `[base]` entry is compared with its definition.

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;

use pandra_package::AgentName;

use super::{GuildFile, Member};
use crate::base_lock::{BasePlan, SourceUpgrade, plan_source};
use crate::definition::DefinitionErrors;
use crate::lockfile::{LockedBase, locked_base, required, walk_lockfile};
use crate::lockfile_write::{key, pinned};
use crate::staleness::{ComponentRef, LockChange, changed, same_component};

/// The version of `pandra-guild.lock` this Pandra writes, and the only one it reads: the guild
/// lockfile has no older version to rewrite.
const GUILD_LOCKFILE_VERSION: u32 = 1;

/// The top-level keys and tables of a guild lockfile.
const ROOT_KEYS: &[&str] = &["version", "member"];

/// A `pandra-guild.lock`.
///
/// One that [`GuildLock::parse`] returns has a member name in every entry that no other entry has,
/// and pins that follow the rules of `pandra.lock`'s `[base]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildLock {
    /// The `[[member]]` entries in file order.
    pub members: Vec<LockedMember>,
}

/// One `[[member]]` entry: the member's name and its pin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedMember {
    /// The member the entry pins.
    pub name: AgentName,
    /// The member's source as the guild file writes it, its commit for a Git member, and the
    /// digest of its package.
    pub pin: LockedBase,
}

impl GuildLock {
    /// Parses and validates the text of `pandra-guild.lock`.
    ///
    /// # Errors
    ///
    /// Returns every problem in file order: text that is not TOML (that problem alone), a
    /// `version` that is not 1, entries that are not completely pinned, and two entries with one
    /// name. Keys and tables it does not know are ignored.
    pub fn parse(text: &str) -> Result<Self, DefinitionErrors> {
        let mut members = Vec::new();
        let mut names = BTreeSet::new();
        walk_lockfile(
            text,
            ROOT_KEYS,
            GUILD_LOCKFILE_VERSION,
            GUILD_LOCKFILE_VERSION,
            |walker, field| {
                for at in walker.tables(field) {
                    let entries = walker.entries(&at.path, at.table);
                    let name = required(walker, &at, &entries, "name", |text| {
                        let name = AgentName::from_str(text).map_err(|e| e.to_string())?;
                        if names.insert(name.clone()) {
                            Ok(name)
                        } else {
                            Err("names a member an entry before it pins".to_owned())
                        }
                    });
                    let pin = locked_base(walker, &at, &["name"]);
                    if let (Some(name), Some(pin)) = (name, pin) {
                        members.push(LockedMember { name, pin });
                    }
                }
            },
        )?;
        Ok(Self { members })
    }

    /// Writes the lockfile's canonical text: `version = 1`, then one `[[member]]` per entry in
    /// the order of `members`, with `name`, the source keys, `revision`, and `digest`, one blank
    /// line between tables, and a final newline.
    pub fn to_text(&self) -> String {
        let mut text = format!("version = {GUILD_LOCKFILE_VERSION}\n");
        for member in &self.members {
            text.push_str("\n[[member]]\n");
            key(&mut text, "name", member.name.as_str());
            pinned(
                &mut text,
                &member.pin.source,
                member.pin.revision.as_deref(),
                &member.pin.digest,
            );
        }
        text
    }

    /// Returns the entry of the member named `name`.
    pub fn member(&self, name: &str) -> Option<&LockedMember> {
        self.members
            .iter()
            .find(|member| member.name.as_str() == name)
    }
}

/// The result of comparing a guild file with its lockfile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildStaleness {
    /// Whether the guild has a remote member, so it cannot run one without a lockfile.
    pub requires_lockfile: bool,
    /// What differs: the members' changes in member order, then the entries without a member in
    /// file order.
    pub changes: Vec<GuildLockChange>,
}

impl GuildStaleness {
    /// Reports whether the lockfile needs updating: something differs, or a required lockfile is
    /// missing (every remote member is then added).
    pub fn is_stale(&self) -> bool {
        !self.changes.is_empty()
    }
}

/// One difference between the guild file and its lockfile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildLockChange {
    /// The member, or the name of an entry without one.
    pub member: AgentName,
    /// What differs.
    pub kind: GuildChangeKind,
}

/// How a member and its entry differ.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuildChangeKind {
    /// The member has no entry.
    Added,
    /// The entry has no member, or is for another repository, subdirectory, registry, or kind.
    Removed,
    /// The entry is for the member's source but differs in one key: `tag`, `branch`, `rev`, or
    /// `oci` for a reference's tag or digest.
    Changed {
        /// The key.
        field: &'static str,
        /// The key's value in the guild file; none when the member does not set it.
        declared: Option<String>,
        /// The key's value in the entry; none when the entry does not set it.
        locked: Option<String>,
    },
}

/// Compares `guild` with `lock` (none is the same as an empty one), as `pandra.lock`'s
/// `[base]` is compared: an entry for another component counts as the member's removal and
/// addition, and the sources are compared after normalization.
pub fn guild_staleness(guild: &GuildFile, lock: Option<&GuildLock>) -> GuildStaleness {
    let mut changes = Vec::new();
    let change = |member: &AgentName, kind| GuildLockChange {
        member: member.clone(),
        kind,
    };
    let entries = index(lock);
    for member in remote(guild) {
        match entries.get(&member.name) {
            None => changes.push(change(&member.name, GuildChangeKind::Added)),
            Some(entry) if !same_component(&member.source, &entry.pin.source) => {
                changes.push(change(&member.name, GuildChangeKind::Removed));
                changes.push(change(&member.name, GuildChangeKind::Added));
            }
            Some(entry) => {
                if let Some(LockChange::Changed {
                    field,
                    declared,
                    locked,
                    ..
                }) = changed(ComponentRef::Base, &member.source, &entry.pin.source)
                {
                    changes.push(change(
                        &member.name,
                        GuildChangeKind::Changed {
                            field,
                            declared,
                            locked,
                        },
                    ));
                }
            }
        }
    }
    for entry in orphans(guild, lock) {
        changes.push(change(&entry.name, GuildChangeKind::Removed));
    }
    GuildStaleness {
        requires_lockfile: remote(guild).next().is_some(),
        changes,
    }
}

/// Which members `pandra guild lock --upgrade` resolves again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuildUpgrade {
    /// Every member (`--upgrade`).
    All,
    /// One member (`--upgrade NAME`).
    Member(AgentName),
}

/// What `pandra guild lock` does to every member and entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildLockPlan {
    /// Every member in file order, with its plan; a `path` member's is [`BasePlan::Absent`].
    pub members: Vec<PlannedMember>,
    /// The entries that have no remote member, in file order.
    pub removed: Vec<AgentName>,
}

/// What locking does to one member.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedMember {
    /// The member.
    pub name: AgentName,
    /// Whether its entry stays or it is resolved.
    pub plan: BasePlan,
}

/// Plans locking `guild` against `lock`, resolving again the members `upgrade` selects.
pub fn plan_guild_lock(
    guild: &GuildFile,
    lock: Option<&GuildLock>,
    upgrade: Option<&GuildUpgrade>,
) -> GuildLockPlan {
    let entries = index(lock);
    let members = guild
        .members
        .iter()
        .map(|member| {
            let selected = match upgrade {
                Some(GuildUpgrade::All) => SourceUpgrade::Upgrade,
                Some(GuildUpgrade::Member(name)) if *name == member.name => SourceUpgrade::Upgrade,
                Some(GuildUpgrade::Member(_)) | None => SourceUpgrade::Keep,
            };
            let locked = entries.get(&member.name).map(|entry| &entry.pin);
            PlannedMember {
                name: member.name.clone(),
                plan: plan_source(&member.source, locked, selected),
            }
        })
        .collect();
    GuildLockPlan {
        members,
        removed: orphans(guild, lock)
            .map(|entry| entry.name.clone())
            .collect(),
    }
}

/// The members a lockfile pins: those with a Git or OCI source.
fn remote(guild: &GuildFile) -> impl Iterator<Item = &Member> {
    guild
        .members
        .iter()
        .filter(|member| member.source.is_external())
}

/// The entries of `lock` by name, so that matching a guild with many members takes time that
/// grows with its size rather than with its square.
fn index(lock: Option<&GuildLock>) -> BTreeMap<&AgentName, &LockedMember> {
    lock.into_iter()
        .flat_map(|lock| &lock.members)
        .map(|entry| (&entry.name, entry))
        .collect()
}

/// The entries of `lock` that no remote member of `guild` has, in file order.
fn orphans<'l>(
    guild: &GuildFile,
    lock: Option<&'l GuildLock>,
) -> impl Iterator<Item = &'l LockedMember> {
    let names: BTreeSet<&AgentName> = remote(guild).map(|member| &member.name).collect();
    lock.into_iter()
        .flat_map(|lock| &lock.members)
        .filter(move |entry| !names.contains(&entry.name))
}
