//! `pandra guild run`: what a member's name stands for, the reference a run of it takes, with a
//! remote member's pinned package fetched first.

use pandra_config::{MemberPreload, MemberProfile};
use pandra_fs::Budget;
use pandra_package::Untrusted;
use pandra_project::{GUILD_LOCKFILE, Guild, LockedBase, Member};
use pandra_protocol::{
    Backend, HarnessKind, InteractionMode, MemberLabel, ProfileInUse, RunGuildLabel,
};

use super::profile::member_preload;
use super::{
    GuildOptions, OpenedGuild, Pins, charge_member, guild_path, locked_pin, member_project,
    pin_reference, require_member, stored_pin,
};
use crate::agents::{BuildChain, FetchFor, canonical_lockfile, fetch_agent};
use crate::config::load::load_lenient;
use crate::error::require_utf8;
use crate::net::Net;
use crate::run::{RunOptions, VmOptions, refuse_backend};
use crate::unreadable::{Reached, read_package};
use crate::{Context, OpError};

/// What `pandra guild run` asks for: the member, and the options of its command line that decide
/// the profile and its values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberRunRequest {
    /// The member's name.
    pub name: String,
    /// The guild's options.
    pub guild: GuildOptions,
    /// `--target`.
    pub target: Option<String>,
    /// `--harness`.
    pub harness: Option<HarnessKind>,
    /// `--provider`.
    pub provider: Option<String>,
    /// `--backend`.
    pub backend: Option<Backend>,
    /// `--cpus` and `--memory`.
    pub vm: VmOptions,
    /// How the run talks to the harness, which the VM backend refuses for `--tui` and `--acp`.
    pub interaction: InteractionMode,
}

/// What a member's name stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberRun {
    /// The reference that runs the member: its pinned package, or its project's canonical
    /// directory.
    pub reference: String,
    /// What the run records: the guild file's absolute path and identity, the member's name, and
    /// the applied profile, with no quest.
    pub label: RunGuildLabel,
    /// The applied profile's values for the member, or only its effort when the command line
    /// chose where the run goes; `None` without a profile or an entry for the member.
    pub profile: Option<MemberProfile>,
    /// The member's `preload-skills`, which a new session of it takes.
    pub preload: Option<MemberPreload>,
    /// What the member line says of the profile.
    pub shown: ProfileInUse,
}

/// Resolves the member `request` names to the reference a run of it takes, a dry run's included,
/// with the profile chosen before anything is read or fetched: a remote member's pinned package is
/// fetched by its pin when the store lacks it, and checked against its pin before anything is
/// kept. A remote member needs a fresh lockfile; a `path` member never reads it. A `--target`,
/// `--harness`, or `--provider` chooses where the run goes, so it sets aside the profile's harness
/// and model for the member.
///
/// # Errors
///
/// The errors of opening the guild, `member_not_found`, `profile_not_found`, the lockfile's
/// errors for a remote member, and for a `path` member `guild_invalid` when it leads out of the
/// guild's directory and the errors of opening its project; `path_invalid` when the guild file's
/// path is not UTF-8; and the errors of fetching, such as `offline_unavailable` with `--offline`
/// or `digest_mismatch`.
pub async fn member_run(cx: &Context, request: &MemberRunRequest) -> Result<MemberRun, OpError> {
    let config = load_lenient(cx)?;
    let options = RunOptions {
        backend: request.backend,
        vm: request.vm.clone(),
        ..RunOptions::default()
    };
    // Before the member's package is fetched: the flag's backend before the guild is even
    // opened, then the configuration's for the member. The run's own steps come once the member
    // is planned; this refusal has none.
    let refuse = |identity: Option<&str>| {
        refuse_backend(
            cx,
            (config.configuration(), identity),
            &options,
            &Untrusted(&request.name).to_string(),
            || None,
        )
    };
    refuse(None)?;
    let opened = OpenedGuild::open(cx, &request.guild)?;
    let guild = &opened.guild;
    let file = guild_path(guild)?;
    let identity = cx.guild_identity(guild.dir())?;
    let member = require_member(guild, &request.name)?;
    if request.backend.is_none() {
        refuse(Some(&cx.member_identity(guild, member)?))?;
    }
    let mut applied = opened.profile(cx)?;
    let shown = applied.in_use(guild);
    let chooses_where =
        request.target.is_some() || request.harness.is_some() || request.provider.is_some();
    let profile = applied.members.remove(&member.name).map(|profile| {
        if chooses_where {
            MemberProfile {
                harness: None,
                model: None,
                ..profile
            }
        } else {
            profile
        }
    });
    let pins = Pins::read(cx, guild, &[member])?;
    let budget = &mut cx.read_budget();
    let reference = member_reference_in(cx, guild, member, pins.of(member), budget).await?;
    Ok(MemberRun {
        reference,
        label: RunGuildLabel {
            guild: MemberLabel {
                file,
                identity,
                member: member.name.clone(),
                profile: applied.name,
            },
            quest: None,
        },
        profile,
        preload: member_preload(guild, member),
        shown,
    })
}

/// The reference a run of `member` takes: for a remote member, its package `pin` pins, read from
/// the store when it records the pin and fetched otherwise, and charged to `budget` either way;
/// for a `path` member, its project's canonical directory.
///
/// # Errors
///
/// `digest_mismatch` when the store records another package for the pin, `store_corrupt` when the
/// recorded package cannot be read, the errors of fetching, `package_too_large` when `budget` has
/// too little left, and for a `path` member the errors of [`member_project`].
pub(super) async fn member_reference_in(
    cx: &Context,
    guild: &Guild,
    member: &Member,
    pin: Option<&LockedBase>,
    budget: &mut Budget,
) -> Result<String, OpError> {
    let Some(pin) = pin else {
        let project = member_project(guild, member)?;
        return Ok(require_utf8(project.dir())?.to_owned());
    };
    let reference = pin_reference(member, pin);
    // What the store holds for the pin must be the pinned package, as the run takes it; a
    // recorded pin is run as it is, fetching nothing.
    if let Some(stored) = stored_pin(cx, member, pin)? {
        let reached = Reached::Agent {
            identity: &stored.identity,
            reference: &reference,
        };
        let package = read_package(cx, &stored.package, reached)?;
        charge_member(&package, budget, member)?;
        return Ok(reference);
    }
    let lockfile = canonical_lockfile(guild.dir(), GUILD_LOCKFILE)?;
    let (fetched, _) = fetch_agent(
        cx,
        &Net::new(cx),
        &member.source,
        locked_pin(pin),
        &BuildChain::default(),
        budget,
        FetchFor::Member {
            name: &member.name,
            lockfile: &lockfile,
        },
    )
    .await?;
    // The run that follows takes the package from the store, as a run's fetch shows them.
    fetched.emit_warnings(cx);
    Ok(reference)
}
