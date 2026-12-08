//! `pandra guild list`: every member with whether it is ready to run, from local state only.

use pandra_config::ConfigRead;
use pandra_project::{GUILD_LOCKFILE, LockedBase, Member, Profile, Quest, guild_staleness};
use pandra_protocol::{
    ErrorCode, GuildListDocument, GuildMemberEntry, GuildProfileEntry, GuildProfileMember,
    GuildQuestCheck, GuildQuestEntry, GuildQuestStep, Identity, Issue, IssueCode, SCHEMA_VERSION,
};

use super::profile::member_preload;
use super::{
    AppliedProfile, Guild, GuildOptions, OpenedGuild, blockers, check_fresh, guild_path,
    insert_detail, member_project, not_in_store, pin_reference, project_lock_blockers, stored_pin,
};
use crate::agent::{AgentFacts, CodeCompared, MemberLayers, agent_entry, listed_readiness};
use crate::config::load::load_lenient;
use crate::error::require_utf8;
use crate::session::ancestry::nested_blocker;
use crate::{Context, OpError, StoredAgent};

/// `pandra guild list`: lists the members, each with what stops it from running and the harness
/// it would run on with the profile of `options`, else `PANDRA_GUILD_PROFILE`, applied, and the
/// profiles. It never fetches, builds, runs a credential helper, or reads a secret value, and it
/// creates nothing: the store and the session records are read as they are.
///
/// # Errors
///
/// The errors of opening the guild, `profile_not_found`, `lockfile_invalid` for a guild lockfile
/// that cannot be read, `configuration_not_found` when the configuration file that was named does
/// not exist, and the errors of reading the store.
pub async fn guild_list(
    cx: &Context,
    options: &GuildOptions,
) -> Result<GuildListDocument, OpError> {
    // A listing creates nothing, so `quest inspect`, which must change nothing, can tell from
    // this same call whether the listing it points at succeeds.
    let cx = &cx.for_planning();
    let opened = OpenedGuild::open(cx, options)?;
    let guild = &opened.guild;
    let applied = opened.profile(cx)?;
    // A lockfile that is missing although required, or stale, blocks every remote member; one
    // that cannot be read fails the listing.
    let (lock, lock_blockers) = match check_fresh(cx, guild) {
        Ok(lock) => (Some(lock), Vec::new()),
        Err(error) if error.code() == ErrorCode::LockfileInvalid => return Err(error),
        Err(error) => (guild.read_lock()?, blockers(error)?),
    };
    // A member whose entry differs from it has no pin until it is locked again.
    let changed: Vec<String> = guild_staleness(guild.file(), lock.as_ref())
        .changes
        .into_iter()
        .map(|change| change.member.to_string())
        .collect();
    let config = load_lenient(cx)?;
    let nested = nested_blocker(cx);
    let listing = Listing {
        guild,
        profile: &applied,
        config: &config,
        nested: nested.as_ref(),
    };
    let mut members = Vec::new();
    for member in &guild.file().members {
        cx.cancel().check()?;
        let entry = if member.source.is_external() {
            let pin = lock
                .as_ref()
                .filter(|_| !changed.iter().any(|name| name == member.name.as_str()))
                .and_then(|lock| lock.member(member.name.as_str()))
                .map(|entry| &entry.pin);
            remote_entry(cx, &listing, member, pin, &lock_blockers)?
        } else {
            local_entry(cx, &listing, member)?
        };
        members.push(entry);
    }
    Ok(GuildListDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        guild: guild_path(guild)?,
        members,
        quests: guild.quests().iter().map(quest_entry).collect(),
        profile: applied.name.map(|name| name.to_string()),
        profiles: guild.file().profiles.iter().map(profile_entry).collect(),
        warnings: Vec::new(),
    })
}

/// The entry of `profile`: what it chooses for each member, as the guild file writes it.
fn profile_entry(profile: &Profile) -> GuildProfileEntry {
    GuildProfileEntry {
        name: profile.name.to_string(),
        members: profile
            .members
            .iter()
            .map(|entry| GuildProfileMember {
                name: entry.member.to_string(),
                harness: entry.harness.as_ref().map(|harness| harness.value),
                model: entry.model.as_ref().map(|model| model.value.clone()),
                effort: entry.effort.as_ref().map(|effort| effort.value),
            })
            .collect(),
    }
}

/// The entry of `quest`: its steps with their members or scripts, and checks.
fn quest_entry(quest: &Quest) -> GuildQuestEntry {
    GuildQuestEntry {
        name: quest.name.to_string(),
        description: quest.description.clone(),
        steps: quest
            .steps
            .iter()
            .map(|step| GuildQuestStep {
                name: step.name.to_string(),
                member: step.doer.member().map(ToString::to_string),
                run: step.doer.run().map(str::to_owned),
                checks: step
                    .checks
                    .iter()
                    .map(|check| GuildQuestCheck {
                        name: check.name.to_string(),
                        member: check.doer.member().map(ToString::to_string),
                        run: check.doer.run().map(str::to_owned),
                        needs: check
                            .needs
                            .iter()
                            .map(|&at| step.checks[at].name.to_string())
                            .collect(),
                        rerun: check.rerun,
                    })
                    .collect(),
            })
            .collect(),
    }
}

/// What every member's entry is built from.
struct Listing<'a> {
    guild: &'a Guild,
    /// The profile the listing applies.
    profile: &'a AppliedProfile,
    config: &'a ConfigRead,
    /// What stops every member from running in a nested invocation.
    nested: Option<&'a Issue>,
}

/// The entry of the remote `member`, pinned by `pin` when the lockfile has an entry for it, with
/// the lockfile's own blockers first.
fn remote_entry(
    cx: &Context,
    listing: &Listing<'_>,
    member: &Member,
    pin: Option<&LockedBase>,
    lock_blockers: &[Issue],
) -> Result<GuildMemberEntry, OpError> {
    let Listing {
        guild,
        profile,
        config,
        nested,
    } = *listing;
    let mut entry = GuildMemberEntry {
        name: member.name.to_string(),
        agent: cx.member_identity(guild, member)?,
        reference: None,
        package_digest: None,
        description: None,
        harness: None,
        model: None,
        ready: Some(false),
        blockers: nested.cloned().into_iter().collect(),
    };
    if let Some(pin) = pin {
        let reference = pin_reference(member, pin);
        entry.reference = Some(reference.clone());
        entry.package_digest = Some(pin.digest);
        match stored_pin(cx, member, pin) {
            Ok(Some(fetched)) => {
                let stored = StoredAgent {
                    identity: fetched.identity,
                    reference,
                    package: fetched.package,
                    held_by: pandra_state::HeldBy::Pin {
                        lockfile: guild.dir().join(GUILD_LOCKFILE),
                    },
                };
                // Only its description, harness, and blockers are shown, so no holders are named.
                let preload = member_preload(guild, member);
                let layers = MemberLayers {
                    profile: profile.of(&member.name),
                    preload: preload.as_ref(),
                };
                let (listed, model) = agent_entry(
                    cx,
                    stored,
                    member.name.to_string(),
                    None,
                    config,
                    nested,
                    layers,
                )?;
                entry.description = listed.description;
                entry.harness = listed.harness;
                entry.model = model;
                entry.blockers = listed.blockers;
            }
            Ok(None) => entry
                .blockers
                .extend(blockers(not_in_store(cx, &reference, &[]))?),
            Err(error) => entry.blockers.extend(pin_blockers(error)?),
        }
    }
    entry.blockers.splice(0..0, lock_blockers.iter().cloned());
    entry.ready = Some(entry.blockers.is_empty());
    Ok(entry)
}

/// The blockers of a remote member whose pinned package `stored_pin` could not look up: the
/// blocker `record_invalid` for its identity's record that cannot be used, with the record's file
/// and the first step of the error, so that the other members are listed, and `blockers`
/// otherwise.
///
/// # Errors
///
/// `error` itself when no issue shows it.
fn pin_blockers(error: OpError) -> Result<Vec<Issue>, OpError> {
    if error.code() != ErrorCode::RecordInvalid {
        return blockers(error);
    }
    let object = error.to_error_object();
    let mut issue = Issue {
        code: IssueCode::RecordInvalid,
        message: object.message,
        details: object.details,
    };
    if let Some(step) = object
        .remediation
        .into_iter()
        .next()
        .and_then(|step| step.command)
    {
        insert_detail(&mut issue, "step", step.into());
    }
    Ok(vec![issue])
}

/// The entry of the `path` member `member`: its project is opened and its lockfile checked, and
/// nothing is built, so whether it is ready is not known.
fn local_entry(
    cx: &Context,
    listing: &Listing<'_>,
    member: &Member,
) -> Result<GuildMemberEntry, OpError> {
    let Listing {
        guild,
        profile,
        config,
        nested,
    } = *listing;
    let dir = guild
        .project_dir(member)?
        .expect("a path member has a project directory");
    let agent = cx.local_identity(&dir)?.to_string();
    // The directory itself, which a worktree's identity is not.
    let reference = require_utf8(&dir)?.to_owned();
    let mut found: Vec<Issue> = nested.cloned().into_iter().collect();
    let description = match member_project(guild, member) {
        Ok(project) => {
            found.extend(project_lock_blockers(cx, &project)?);
            project.definition().description().map(ToOwned::to_owned)
        }
        Err(error) => {
            found.extend(blockers(error)?);
            None
        }
    };
    let identity = Identity::LocalPath(agent.clone());
    // The listing builds nothing, so it checks no instructions and the member's preloads change
    // nothing it shows.
    let facts = AgentFacts {
        member: MemberLayers {
            profile: profile.of(&member.name),
            ..MemberLayers::default()
        },
        // A `path` member runs as `pandra run .` runs a project.
        ..AgentFacts::new(
            cx,
            &agent,
            &identity,
            &reference,
            &reference,
            CodeCompared::No,
        )
    };
    // The harness and the blockers as `agent list` reports them, from the run's own selection.
    let listed = listed_readiness(cx, &facts, config.configuration(), |_, checks, issue| {
        checks
            .problems
            .into_issues()
            .into_iter()
            .chain(issue)
            .collect()
    });
    found.extend(listed.blockers);
    Ok(GuildMemberEntry {
        name: member.name.to_string(),
        reference: Some(reference),
        agent,
        package_digest: None,
        description,
        harness: listed.harness,
        model: listed.model,
        ready: None,
        blockers: found,
    })
}
