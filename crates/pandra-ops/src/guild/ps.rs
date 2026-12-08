//! `pandra guild ps`: the sessions that runs of the guild created, from local state only.

use pandra_protocol::{GuildPsDocument, GuildSessionEntry, SCHEMA_VERSION};
use pandra_state::Sessions;

use super::{guild_path, open_guild};
use crate::session::{ListRequest, list_sessions, summarize};
use crate::{Context, OpError};

/// `pandra guild ps`: lists the sessions whose recorded guild file has the guild's identity, so
/// the sessions of every worktree of the repository, the most recently active first, as
/// `pandra ps` lists sessions. The recorded identity is only compared, never opened, and the
/// guild's lockfile is never read.
///
/// # Errors
///
/// The errors of opening the guild and of [`list_sessions`], and `record_invalid` or `io_error`
/// when a run record cannot be read.
pub fn guild_ps(cx: &Context, request: ListRequest) -> Result<GuildPsDocument, OpError> {
    let opened = open_guild(cx)?;
    let guild = guild_path(&opened)?;
    let identity = cx.guild_identity(opened.dir())?;
    let listing = list_sessions(cx)?;
    let sessions = Sessions::open(cx.dirs())?;
    let mut entries = Vec::new();
    for record in &listing.sessions {
        let Some(label) = record
            .guild
            .as_ref()
            .filter(|label| label.guild.identity == identity)
        else {
            continue;
        };
        if !request.all.includes(record.state) {
            continue;
        }
        entries.push(GuildSessionEntry {
            session: summarize(&sessions, record)?,
            member: label.guild.member.clone(),
            quest: label.quest.clone(),
        });
    }
    Ok(GuildPsDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        guild,
        sessions: entries,
        warnings: listing.warnings,
    })
}
