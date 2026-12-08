//! `pandra quest inspect`: one quest that was carried out, its record, its state, and the step it
//! is on, read without changing anything.
//!
//! The record and the output are input an agent could have written; they are read as
//! `quest wait` reads them, through records opened for reading only, so the command creates no
//! directory.

use std::io;

use pandra_package::{Escaped, Untrusted};
use pandra_protocol::{ErrorCode, QuestInspectDocument, QuestListEntry, SCHEMA_VERSION};
use pandra_state::{LockAttempt, SessionError, Sessions};

use super::list::guild_list;
use super::quest::History;
use super::quest_list::step_of;
use super::quests::{ended_document, not_found, read_output, running_document, select_in};
use super::{GuildOptions, open_guild};
use crate::remedy::pandra_command;
use crate::{Context, OpError, Remediation};

/// What `pandra quest inspect` shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestInspectRequest {
    /// The quest's full ID or a prefix of it.
    pub quest: String,
    /// Whether the document holds every turn of the quest.
    pub history: bool,
}

/// Shows the quest `request` names: its record, whether it runs, the step it is on, and how it
/// ended, as `quest wait` reports it.
///
/// # Errors
///
/// `quest_id_not_found` and `quest_ambiguous` for a QUEST that selects no one quest of those on
/// the machine, also on a machine without a data directory, `record_invalid` for a full ID whose
/// record cannot be used, and the errors of reading its lock and its output. A
/// `quest_id_not_found` for a QUEST that the guild file found from the current directory declares
/// as a quest's name says so, with the step `pandra guild list --json` when that command would
/// succeed.
pub async fn quest_inspect(
    cx: &Context,
    request: QuestInspectRequest,
) -> Result<QuestInspectDocument, OpError> {
    let QuestInspectRequest { quest, history } = request;
    match inspected(cx, &quest, history.then(History::default)) {
        Err(error) if error.code() == ErrorCode::QuestIdNotFound => {
            Err(named(cx, &quest, error).await)
        }
        inspected => inspected,
    }
}

/// The error for `argument`, which selects no quest: `error` unless the guild file found from the
/// current directory declares a quest of that name. Neither read creates anything, and a failure
/// of either gives `error`, or the name's error without its step.
async fn named(cx: &Context, argument: &str, error: OpError) -> OpError {
    let Ok(guild) = open_guild(cx) else {
        return error;
    };
    if guild.quest(argument).is_none() {
        return error;
    }
    let named = OpError::new(
        ErrorCode::QuestIdNotFound,
        format!(
            "{} is the name of a quest of {}, not a quest ID",
            Untrusted(argument),
            Escaped(guild.path().display())
        ),
    );
    // The step is given only where it runs: `guild list` reads the lockfile, the configuration,
    // and the store, any of which can fail, and creates nothing.
    if guild_list(cx, &GuildOptions::default()).await.is_err() {
        return named;
    }
    named.with_remediation(Remediation {
        command: pandra_command(cx, ["guild", "list", "--json"]),
        needs_user: false,
        description: "show the quest's definition".to_owned(),
    })
}

/// The document of the quest `quest` selects, with every turn of it when there is a `history` to
/// read them into.
fn inspected(
    cx: &Context,
    quest: &str,
    history: Option<History>,
) -> Result<QuestInspectDocument, OpError> {
    let sessions = match Sessions::read_only(cx.dirs()) {
        Ok(sessions) => sessions,
        Err(SessionError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => {
            return Err(not_found(quest));
        }
        Err(error) => return Err(error.into()),
    };
    let record = select_in(cx, &sessions, quest)?;
    // The lock is dropped at once, as a listing drops it: it is never held while the output is
    // read.
    let running = match sessions.try_lock_quest(&record.id)? {
        LockAttempt::Gone => return Err(not_found(quest)),
        LockAttempt::Busy => true,
        LockAttempt::Acquired(_) => false,
    };
    let (mut attempt, history) = read_output(&sessions, &record.id, history)?;
    let step = step_of(&sessions, &record.id, attempt.step.take())?;
    let wait = if running {
        running_document(&record)
    } else {
        ended_document(&record, attempt).0
    };
    Ok(QuestInspectDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        quest: QuestListEntry {
            quest_id: record.id,
            name: record.name.to_string(),
            guild: record.guild,
            profile: record.profile.map(|profile| profile.to_string()),
            step,
            running,
            outcome: wait.outcome,
            exit_code: wait.exit_code,
            started_at: record.started_at,
        },
        workspace: record.workspace.path,
        usage: wait.usage,
        answer: wait.answer,
        error: wait.error,
        history: history.map(History::into_turns),
        warnings: Vec::new(),
    })
}
