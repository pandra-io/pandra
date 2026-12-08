//! `pandra guild sync`: prepares every member as `pandra sync` prepares one agent, once every
//! member it acts on is checked.

use pandra_config::resolve_backend;
use pandra_package::Escaped;
use pandra_project::{Guild, LockedBase, Member};
use pandra_protocol::{
    Backend, ErrorCode, Event, GuildDocument, GuildMemberOutcome, HarnessKind, Issue, IssueCode,
    MemberOutcome, SCHEMA_VERSION,
};
use serde_json::json;

use super::profile::member_preload;
use super::{
    GuildOptions, OpenedGuild, Pins, blockers, charge_member, guild_command, guild_path,
    is_approval, member_project, named, pin_reference, project_lock_blockers, selected, stored_pin,
};
use crate::config::load::load_lenient;
use crate::error::require_utf8;
use crate::problems::Problems;
use crate::remedy::pandra_command;
use crate::sync::{SyncRequest, Target, incomplete, sync_target, target};
use crate::{Context, LockfileMode, OpError, Remediation};

/// What `guild sync` is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildSyncRequest {
    /// The members to prepare; every member when empty.
    pub names: Vec<String>,
    /// The harness to prepare every member for (`--harness`).
    pub harness: Option<HarnessKind>,
    /// Whether a `path` member's `pandra.lock` may be brought up to date (`--lock-update`).
    pub lockfile: LockfileMode,
    /// For a `path` member, fetch its sources and install the tools without building it
    /// (`--no-install-project`).
    pub no_install_project: bool,
    /// The guild's options, whose profile's harness each member it names is prepared for.
    pub guild: GuildOptions,
    /// The backend to prepare every member for (`--backend`), over the configuration's.
    pub backend: Option<Backend>,
}

/// `pandra guild sync`: checks every selected member, then prepares each, reporting every member.
/// What cannot be prepared now does not stop the other members.
///
/// # Errors
///
/// The errors of opening the guild, `member_not_found`, `profile_not_found`, and the lockfile's
/// errors; then one
/// `preflight_failed` listing every member's problem (a pinned package the store lacks, one not
/// approved or changed since its approval, a project that cannot be opened, or whose `pandra.lock`
/// is missing or stale without `--lock-update`) with `pandra lock` in each such member's
/// directory, `pandra guild pull`, and `pandra guild trust` as the steps, and
/// `package_too_large` when the stored packages together exceed the command's budget, before
/// anything is prepared; the errors of preparing, among them `package_too_large`
/// when a project's sources and files exceed what is left; and `sync_incomplete` listing what is
/// missing for each member, with every member's outcome and the members' warnings in its
/// details.
pub async fn guild_sync(cx: &Context, request: GuildSyncRequest) -> Result<GuildDocument, OpError> {
    // Every member's build takes a project another member's build built, and its base.
    let cx = &cx.keeping_builds();
    let opened = OpenedGuild::open(cx, &request.guild)?;
    let guild = &opened.guild;
    let members = selected(guild, &request.names)?;
    let applied = opened.profile(cx)?;
    let pins = Pins::read(cx, guild, &members)?;
    // One budget for every package and project the command reads.
    let mut budget = cx.read_budget();
    let mut targets = Vec::new();
    let mut problems = Vec::new();
    if request.no_install_project {
        refuse_vm_sources_only(cx, guild, &members, request.backend)?;
    }
    for member in &members {
        let written = match checked(cx, guild, member, pins.of(member), &request)? {
            Ok(written) => written,
            Err(found) => {
                problems.extend(named(member, found));
                continue;
            }
        };
        let profile_harness = applied
            .of(&member.name)
            .and_then(|profile| profile.harness.as_ref())
            .map(|harness| harness.value);
        let sync = member_request(&request, guild, member, profile_harness);
        match target(cx, &written, &sync).await {
            Ok(found) => {
                if let Target::Loaded(agent) = &found {
                    charge_member(agent.package(), &mut budget, member)?;
                }
                targets.push((*member, written, sync, found));
            }
            Err(error) => problems.extend(named(member, blockers(error)?)),
        }
    }
    if !problems.is_empty() {
        return Err(not_ready(cx, problems, &request));
    }
    let mut outcomes = Vec::new();
    let mut warnings = Vec::new();
    let mut missing = Problems::default();
    for (member, written, sync, found) in targets {
        cx.cancel().check()?;
        let synced = Box::pin(sync_target(cx, &written, found, &sync, &mut budget)).await?;
        let outcome = if synced.missing.is_empty() {
            MemberOutcome::Prepared
        } else {
            MemberOutcome::Incomplete
        };
        warnings.extend(named(member, synced.report.warnings));
        for (issue, steps) in synced.missing.into_found() {
            let issue = named(member, [issue]).remove(0);
            missing.add(issue, steps);
        }
        let digest = synced.report.package_digest;
        outcomes.push(GuildMemberOutcome {
            name: member.name.to_string(),
            agent: cx.member_identity(guild, member)?,
            reference: Some(written),
            package_digest: if member.source.is_external() {
                digest
            } else {
                None
            },
            outcome,
            summary: None,
        });
    }
    if !missing.is_empty() {
        // No document carries the warnings, so they are shown as warnings and kept in the details.
        for warning in &warnings {
            cx.emit(Event::Warning(warning.clone()));
        }
        return Err(
            incomplete(missing).with_details(json!({ "members": outcomes, "warnings": warnings }))
        );
    }
    Ok(GuildDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        guild: guild_path(guild)?,
        members: outcomes,
        warnings,
    })
}

/// Refuses `--no-install-project` before any member is prepared when a `path` member, which the
/// form leaves unbuilt, runs on the VM backend, as each member's own sync would refuse it.
///
/// # Errors
///
/// `usage_error`, as `sync` gives it.
fn refuse_vm_sources_only(
    cx: &Context,
    guild: &Guild,
    members: &[&Member],
    backend: Option<Backend>,
) -> Result<(), OpError> {
    let config = load_lenient(cx)?;
    for member in members.iter().filter(|member| !member.source.is_external()) {
        let identity = cx.member_identity(guild, member)?;
        if resolve_backend(config.configuration(), &identity, backend).value == Backend::Vm {
            return Err(crate::sync::sources_only_on_the_vm());
        }
    }
    Ok(())
}

/// What `member`'s `sync` is given, once the member is checked: its pinned reference, whose stored
/// package must be the pinned one (`target` finds it by commit), or its project's directory, whose
/// `pandra.lock` must be fresh unless `--lock-update` brings it up to date; or the problems that
/// stop it.
///
/// # Errors
///
/// An error no issue can show.
fn checked(
    cx: &Context,
    guild: &Guild,
    member: &Member,
    pin: Option<&LockedBase>,
    request: &GuildSyncRequest,
) -> Result<Result<String, Vec<Issue>>, OpError> {
    let found = match pin {
        Some(pin) => match stored_pin(cx, member, pin) {
            Ok(_) => return Ok(Ok(pin_reference(member, pin))),
            Err(error) => error,
        },
        None => match member_project(guild, member) {
            Ok(project) => {
                let stale = match request.lockfile {
                    LockfileMode::Frozen => project_lock_blockers(cx, &project)?,
                    LockfileMode::Update => Vec::new(),
                };
                if stale.is_empty() {
                    return Ok(Ok(require_utf8(project.dir())?.to_owned()));
                }
                return Ok(Err(stale));
            }
            Err(error) => error,
        },
    };
    Ok(Err(blockers(found)?))
}

/// The `sync` of `member`: `--harness` for every member, else the profile's `harness` for the
/// member, `--lock-update` and `--no-install-project` only for a `path` member, and the member's
/// preloads, which its runs take.
fn member_request(
    request: &GuildSyncRequest,
    guild: &Guild,
    member: &Member,
    profile_harness: Option<HarnessKind>,
) -> SyncRequest {
    let local = !member.source.is_external();
    SyncRequest {
        reference: None,
        harness: request.harness.or(profile_harness),
        lockfile: if local {
            request.lockfile
        } else {
            LockfileMode::Frozen
        },
        no_install_project: local && request.no_install_project,
        member_preload: member_preload(guild, member),
        backend: request.backend,
    }
}

/// `preflight_failed` listing `problems`, with the steps that bring a `path` member's
/// `pandra.lock` up to date in its directory, and fetch and approve the pinned packages.
fn not_ready(cx: &Context, problems: Vec<Issue>, request: &GuildSyncRequest) -> OpError {
    let count = problems.len();
    let noun = if count == 1 {
        "problem stops"
    } else {
        "problems stop"
    };
    let guild = |verb: &str| guild_command(cx, verb, request.names.iter().cloned());
    let fetch = problems
        .iter()
        .any(|issue| issue.code == IssueCode::AgentNotFound);
    let approve = problems.iter().any(|issue| is_approval(issue.code));
    // Only a `path` member's `pandra.lock` gets here: the guild's own lockfile fails earlier.
    let relocks: Vec<Remediation> = problems
        .iter()
        .filter(|issue| {
            matches!(
                issue.code,
                IssueCode::LockfileMissing | IssueCode::LockfileStale
            )
        })
        .filter_map(|issue| {
            let details = issue.details.as_ref()?;
            Some(Remediation {
                command: pandra_command(cx, ["lock"]),
                needs_user: false,
                description: format!(
                    "update the pandra.lock of {}, run in {}",
                    details["member"].as_str()?,
                    Escaped(details["directory"].as_str()?)
                ),
            })
        })
        .collect();
    let mut error = OpError::new(
        ErrorCode::PreflightFailed,
        format!("{count} {noun} the guild's members from being prepared; nothing was prepared"),
    )
    .with_issues(problems)
    // No step repeats the sync: the user runs it again once these are done.
    .with_remediations(relocks);
    if fetch {
        error = error.with_remediation(Remediation {
            command: guild("pull"),
            needs_user: false,
            description: "fetch the pinned packages".to_owned(),
        });
    }
    if approve {
        error = error.with_remediation(Remediation {
            command: guild("trust"),
            needs_user: true,
            description: "approve them once you have looked at them".to_owned(),
        });
    }
    error
}
