//! `pandra guild pull`: fetches the pinned package of every remote member the store lacks, checked
//! against its pin, and approves none.

use pandra_protocol::{GuildDocument, GuildMemberOutcome, MemberOutcome, SCHEMA_VERSION};

use super::{Pins, guild_path, local_outcome, locked_pin, open_guild, pin_reference, selected};
use pandra_project::GUILD_LOCKFILE;

use crate::agents::{BuildChain, FetchFor, canonical_lockfile, fetch_agent};
use crate::net::Net;
use crate::pull::pulled_package;
use crate::{Context, OpError};

/// What `guild pull` is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildPullRequest {
    /// The members to pull; every member when empty.
    pub names: Vec<String>,
}

/// `pandra guild pull`: fetches each selected remote member's pinned package that the store
/// lacks, reporting every member: fetched, already present, or local.
///
/// # Errors
///
/// The errors of opening the guild; `member_not_found` for a name that is not a member;
/// `lockfile_missing`, `lockfile_stale`, or `lockfile_invalid` when a selected member is remote;
/// all before anything is fetched; and the errors of fetching, such as `offline_unavailable` for
/// a package the store lacks with `--offline`, or `digest_mismatch`.
pub async fn guild_pull(cx: &Context, request: GuildPullRequest) -> Result<GuildDocument, OpError> {
    let guild = open_guild(cx)?;
    let members = selected(&guild, &request.names)?;
    let pins = Pins::read(cx, &guild, &members)?;
    let path = guild_path(&guild)?;
    let lockfile = canonical_lockfile(guild.dir(), GUILD_LOCKFILE)?;
    let identities = cx.member_identities(&guild, members.iter().copied())?;
    let net = Net::new(cx);
    let chain = BuildChain::default();
    let budget = &mut cx.read_budget();
    let mut outcomes = Vec::new();
    for (member, (agent, dir)) in members.into_iter().zip(identities) {
        cx.cancel().check()?;
        let Some(pin) = pins.of(member) else {
            outcomes.push(local_outcome(member, agent, dir));
            continue;
        };
        let (fetched, package) = fetch_agent(
            cx,
            &net,
            &member.source,
            locked_pin(pin),
            &chain,
            budget,
            FetchFor::Member {
                name: &member.name,
                lockfile: &lockfile,
            },
        )
        .await?;
        fetched.emit_warnings(cx);
        let (outcome, summary) = if fetched.unchanged {
            (MemberOutcome::Present, None)
        } else {
            let summary = pulled_package(cx, &fetched.pinned_reference, &fetched, &package)?;
            (MemberOutcome::Fetched, Some(summary))
        };
        outcomes.push(GuildMemberOutcome {
            name: member.name.to_string(),
            agent,
            reference: Some(pin_reference(member, pin)),
            package_digest: Some(pin.digest),
            outcome,
            summary,
        });
    }
    Ok(GuildDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        guild: path,
        members: outcomes,
        warnings: Vec::new(),
    })
}
