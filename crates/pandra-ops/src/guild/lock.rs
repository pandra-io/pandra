//! `pandra guild lock`: pins every remote member of the guild in `pandra-guild.lock`, fetching
//! and storing the package of each member it pins again, and approving none.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use pandra_fs::{Budget, write_atomic};
use pandra_package::{AgentName, Digest};
use pandra_project::{
    BasePlan, Guild, GuildLock, GuildUpgrade, LockedBase, LockedMember, Member, plan_guild_lock,
    same_component,
};
use pandra_protocol::{
    GuildDocument, GuildMemberOutcome, Identity, Issue, MemberOutcome, PulledPackage,
    SCHEMA_VERSION,
};

use super::{
    check_fresh, guild_path, local_outcome, open_guild, pin_reference, remote_identity,
    require_member, source_identity,
};
use std::path::Path;

use pandra_project::GUILD_LOCKFILE;

use crate::agents::{AgentPin, BuildChain, FetchFor, canonical_lockfile, fetch_agent};
use crate::net::Net;
use crate::project::FILE_MODE;
use crate::pull::pulled_package;
use crate::store::StalePins;
use crate::{Context, OpError};

/// What `guild lock` is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuildLockRequest {
    /// `--check`: report whether the lockfile is up to date, changing nothing.
    Check,
    /// Pin the members that have no entry or whose entry is stale, and keep every other pin.
    Lock,
    /// `--upgrade`: resolve every remote member's tag or branch again, or with a name, that
    /// member's.
    Upgrade(Option<String>),
}

/// `pandra guild lock`: creates or updates the guild's lockfile, reporting every member and every
/// entry it removed.
///
/// # Errors
///
/// The errors of opening the guild; `member_not_found` for an `--upgrade` name that is not a
/// member, before anything is fetched; `lockfile_invalid` for a lockfile that cannot be read;
/// with `--check`, `lockfile_missing` or `lockfile_stale`; `offline_unavailable` for a member to
/// resolve with `--offline`; and the errors of fetching a member, before anything is written.
pub async fn guild_lock(cx: &Context, request: GuildLockRequest) -> Result<GuildDocument, OpError> {
    let guild = open_guild(cx)?;
    let upgrade = match &request {
        GuildLockRequest::Check | GuildLockRequest::Lock => None,
        GuildLockRequest::Upgrade(None) => Some(GuildUpgrade::All),
        GuildLockRequest::Upgrade(Some(name)) => Some(GuildUpgrade::Member(
            require_member(&guild, name)?.name.clone(),
        )),
    };
    let old = if request == GuildLockRequest::Check {
        Some(check_fresh(cx, &guild)?)
    } else {
        guild.read_lock()?
    };
    let (mut document, lock) = resolve_pins(
        cx,
        &guild,
        old.as_ref(),
        upgrade.as_ref(),
        None,
        &mut cx.read_budget(),
    )
    .await?;
    // `--check` writes nothing; it got here only with a fresh lockfile, so nothing was fetched.
    if request != GuildLockRequest::Check {
        let stale = stale_pins(cx, &guild, &lock)?;
        let warnings = write_pins(cx, &guild, old.as_ref(), &lock, stale).await?;
        document.warnings.extend(warnings);
    }
    Ok(document)
}

/// Resolves the pins of `guild` as `guild lock` does, without writing them: every remote member
/// with no entry in `old` or a stale one, and those `upgrade` names, is fetched and stored under
/// `budget`, and every other pin is kept. `chosen` is a member whose ref the caller resolved to a
/// commit already, which is built at that commit rather than resolved again. Returns the document
/// of `guild lock` and the lockfile to write.
///
/// # Errors
///
/// `path_invalid` for a guild file whose path is not UTF-8; `guild_invalid` for a `path` member
/// leading out of the guild, before anything is fetched; `interrupted`; `offline_unavailable`
/// for a member to resolve with `--offline`; and the errors of fetching a member.
pub(crate) async fn resolve_pins(
    cx: &Context,
    guild: &Guild,
    old: Option<&GuildLock>,
    upgrade: Option<&GuildUpgrade>,
    chosen: Option<(&AgentName, &str)>,
    budget: &mut Budget,
) -> Result<(GuildDocument, GuildLock), OpError> {
    let plan = plan_guild_lock(guild.file(), old, upgrade);
    // Everything that can refuse the guild, a `path` member leading out of it among them, is
    // worked out before the first fetch.
    let path = guild_path(guild)?;
    let identities = cx.member_identities(guild, &guild.file().members)?;
    let net = Net::new(cx);
    let chain = BuildChain::default();
    let lockfile = canonical_lockfile(guild.dir(), GUILD_LOCKFILE)?;
    let old_entries = entries_by_name(old);
    let mut entries = Vec::new();
    let mut members = Vec::new();
    let planned = guild
        .file()
        .members
        .iter()
        .zip(&plan.members)
        .zip(identities);
    for ((member, planned), (agent, dir)) in planned {
        cx.cancel().check()?;
        let kept = old_entries.get(&member.name).copied();
        let (pin, outcome, summary) = match (planned.plan, kept) {
            (BasePlan::Absent, _) => {
                members.push(local_outcome(member, agent, dir));
                continue;
            }
            (BasePlan::Keep, Some(kept)) => {
                let pin = LockedBase {
                    source: member.source.clone(),
                    ..kept.pin.clone()
                };
                (pin, MemberOutcome::Unchanged, None)
            }
            // A kept member always has an entry; resolving it is what an entry-less one gets.
            (BasePlan::Keep | BasePlan::Resolve, kept) => {
                let pin = match chosen {
                    Some((name, commit)) if *name == member.name => AgentPin::Commit(commit),
                    _ => AgentPin::Latest,
                };
                resolve(cx, (&net, &chain, &lockfile), member, kept, pin, budget).await?
            }
        };
        members.push(GuildMemberOutcome {
            name: member.name.to_string(),
            agent,
            reference: Some(pin_reference(member, &pin)),
            package_digest: Some(pin.digest),
            outcome,
            summary,
        });
        entries.push(LockedMember {
            name: member.name.clone(),
            pin,
        });
    }
    members.extend(removed_outcomes(old, &plan.removed));
    let document = GuildDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        guild: path,
        members,
        warnings: Vec::new(),
    };
    Ok((document, GuildLock { members: entries }))
}

/// The pins of the lockfile of `guild` that writing `lock` drops: each that no remote member of
/// `lock` names. Read before the guild file or the lockfile is written, so a record that cannot be
/// read refuses the command before it changes either.
///
/// # Errors
///
/// The errors of resolving the guild's directory and of reading the store's records.
pub(crate) fn stale_pins(
    cx: &Context,
    guild: &Guild,
    lock: &GuildLock,
) -> Result<StalePins, OpError> {
    let lockfile = canonical_lockfile(guild.dir(), GUILD_LOCKFILE)?;
    StalePins::scan(cx, lockfile, kept_members(lock))
}

/// The pins of `pandra-guild.lock` that `lock`'s members keep.
pub(crate) fn kept_members(lock: &GuildLock) -> HashSet<(Identity, Digest)> {
    lock.members
        .iter()
        .map(|entry| (remote_identity(&entry.pin.source), entry.pin.digest))
        .collect()
}

/// Writes `lock` as the lockfile of `guild` when its text differs from that of `old`, the
/// lockfile it replaces, then drops `stale`, the pins of [`stale_pins`], and releases their
/// packages: only once the lockfile is written, so a failed fetch or write keeps every package the
/// old lockfile names. Returns the warning of each released package that a session record that
/// cannot be used keeps.
///
/// # Errors
///
/// The errors of writing the file, and of reading and writing the store's records.
pub(crate) async fn write_pins(
    cx: &Context,
    guild: &Guild,
    old: Option<&GuildLock>,
    lock: &GuildLock,
    stale: StalePins,
) -> Result<Vec<Issue>, OpError> {
    let text = lock.to_text();
    if old.map(GuildLock::to_text).as_deref() != Some(text.as_str()) {
        write_atomic(&guild.lock_path(), text.as_bytes(), FILE_MODE)?;
    }
    stale.drop(cx).await
}

/// The entries of `old` by name, so that matching many members with many entries takes time that
/// grows with their number rather than with its square.
pub(crate) fn entries_by_name(old: Option<&GuildLock>) -> BTreeMap<&AgentName, &LockedMember> {
    old.into_iter()
        .flat_map(|lock| &lock.members)
        .map(|entry| (&entry.name, entry))
        .collect()
}

/// What `guild lock` reports for each entry of `old` that `removed` names: the entry is gone.
fn removed_outcomes(old: Option<&GuildLock>, removed: &[AgentName]) -> Vec<GuildMemberOutcome> {
    let removed: BTreeSet<&AgentName> = removed.iter().collect();
    old.iter()
        .flat_map(|lock| &lock.members)
        .filter(|entry| removed.contains(&entry.name))
        .map(|entry| GuildMemberOutcome {
            name: entry.name.to_string(),
            agent: source_identity(&entry.pin.source),
            reference: None,
            package_digest: Some(entry.pin.digest),
            outcome: MemberOutcome::Removed,
            summary: None,
        })
        .collect()
}

/// Resolves `member` now, at `pin`, with the command's network and its one chain, charged to `budget`, and
/// pins what it fetched under the source as the guild file spells it; `kept` is its entry before.
/// The pin is `unchanged`, without a summary, when it is the same as before.
async fn resolve(
    cx: &Context,
    (net, chain, lockfile): (&Net<'_>, &BuildChain, &Path),
    member: &Member,
    kept: Option<&LockedMember>,
    pin: AgentPin<'_>,
    budget: &mut Budget,
) -> Result<(LockedBase, MemberOutcome, Option<PulledPackage>), OpError> {
    let (fetched, package) = fetch_agent(
        cx,
        net,
        &member.source,
        pin,
        chain,
        budget,
        FetchFor::Member {
            name: &member.name,
            lockfile,
        },
    )
    .await?;
    fetched.emit_warnings(cx);
    let pin = LockedBase {
        source: member.source.clone(),
        revision: fetched.commit.clone(),
        digest: fetched.digest,
        location: member.location,
    };
    // The same package of another repository or registry is a new pin, as for `pandra lock`.
    let same = kept.is_some_and(|kept| {
        same_component(&kept.pin.source, &pin.source)
            && kept.pin.digest == pin.digest
            && kept.pin.revision == pin.revision
    });
    if same {
        return Ok((pin, MemberOutcome::Unchanged, None));
    }
    let summary = pulled_package(cx, &fetched.pinned_reference, &fetched, &package)?;
    Ok((pin, MemberOutcome::Pinned, Some(summary)))
}
