//! `pandra quest list`: the quests carried out, newest first, from their records, locks, and
//! output, read from local state only.
//!
//! The records and the output are input an agent could have written: recorded paths are only
//! compared, and the output is read under one budget for the whole listing.

use std::cmp::Reverse;
use std::path::PathBuf;

use pandra_package::{AgentName, ShownCommand};
use pandra_project::{Guild, GuildError};
use pandra_protocol::{
    ErrorCode, Issue, IssueCode, QuestId, QuestListDocument, QuestListEntry, SCHEMA_VERSION,
};
use pandra_state::{ListedQuest, LockAttempt, QuestRecord, RecordProblem, SessionError, Sessions};
use serde_json::json;

use super::quest::{LatestAttempt, Tail, tail_waits};
use crate::remedy::pandra_command;
use crate::session::count;
use crate::{Context, OpError, Remediation};

/// The most of the quests' output one listing reads, in all: the most one quest's output is read
/// up to, so a listing reads no more than one large quest would.
const MAX_LISTED_OUTPUT_BYTES: u64 = 64 * 1024 * 1024;

/// The step `step` that the output of the quest `id` names, checked to be a step's name.
///
/// # Errors
///
/// [`SessionError::Invalid`] naming the quest's events file when `step` is no step's name.
pub(super) fn step_of(
    sessions: &Sessions,
    id: &QuestId,
    step: Option<String>,
) -> Result<Option<String>, SessionError> {
    step.map(|step| match step.parse::<AgentName>() {
        Ok(_) => Ok(step),
        Err(_) => Err(SessionError::Invalid {
            path: sessions.quest_events_file(id),
            problem: RecordProblem::NotJson("a step event names no step".to_owned()),
        }),
    })
    .transpose()
}

/// What `pandra quest list` lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuestListRequest {
    /// Also the quests that ended (`-a`).
    pub all: bool,
    /// The quests of every guild on the machine, not only those of the guild found from the
    /// current directory (`--all-guilds`).
    pub all_guilds: bool,
    /// The global options given, which the step of `guild_not_found` repeats.
    pub output: ListOutput,
}

/// The global options of `pandra quest list` that choose its output.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ListOutput {
    /// Only the short IDs (`-q`).
    pub quiet: bool,
    /// The document as JSON (`--json`).
    pub json: bool,
}

/// `pandra quest list`: the running quests, and with `all` the ended ones, of the guild file found
/// from the current directory, by its identity, or with `all_guilds` of every guild, newest first.
/// A quest whose record or output cannot be used is left out with a warning, and so is a quest
/// whose output would take the listing past what it reads in all.
///
/// # Errors
///
/// `guild_not_found`, with a step that lists every guild, when no guild file is found and the
/// request is not for every guild, `guild_invalid` when something other than a file is at a guild
/// file's path, and `io_error` when the quests cannot be listed.
pub fn quest_list(cx: &Context, request: QuestListRequest) -> Result<QuestListDocument, OpError> {
    let identity = if request.all_guilds {
        None
    } else {
        let dir = Guild::locate(cx.current_dir(), cx.env_vars())
            .map_err(|error| not_found(cx, error, request))?;
        Some(cx.guild_identity(&dir)?)
    };
    let sessions = cx.sessions()?;
    let mut warnings = Vec::new();
    let mut records = Vec::new();
    for listed in sessions.list_quests()? {
        match listed {
            ListedQuest::Record(record) => {
                if identity
                    .as_deref()
                    .is_none_or(|identity| record.guild_identity == identity)
                {
                    records.push(*record);
                }
            }
            ListedQuest::Invalid { id, path, problem } => {
                warnings.push(invalid_record(cx, &id, path, problem));
            }
            ListedQuest::Unreadable(error) => warnings.push(warning(error)),
        }
    }
    // Newest first, so a listing that reaches its budget keeps the newest.
    records.sort_by_key(|record| Reverse((record.started_at, record.id)));
    let mut budget = MAX_LISTED_OUTPUT_BYTES;
    let mut left_out = Vec::new();
    let mut quests = Vec::new();
    for record in records {
        match listed_quest(&sessions, record, request, &mut budget) {
            Ok(Listing::Entry(entry)) => quests.push(entry),
            Ok(Listing::Skipped) => {}
            Ok(Listing::OverBudget(id)) => left_out.push(id),
            Err(error) => warnings.push(warning(error)),
        }
    }
    if !left_out.is_empty() {
        let shown: Vec<String> = left_out.iter().map(QuestId::short).collect();
        warnings.push(Issue {
            code: IssueCode::QuestListIncomplete,
            message: format!(
                "the listing left out {} ({}): it reads at most {} MiB of the quests' output",
                count(left_out.len(), "quest"),
                shown.join(", "),
                MAX_LISTED_OUTPUT_BYTES / (1024 * 1024)
            ),
            details: Some(json!({ "quests": left_out })),
        });
    }
    Ok(QuestListDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        quests,
        warnings,
    })
}

/// What the listing does with one quest.
enum Listing {
    Entry(QuestListEntry),
    /// A quest that is gone, or that ended when only the running ones are listed.
    Skipped,
    /// A quest whose output is larger than what the listing has left to read.
    OverBudget(QuestId),
}

/// The entry of the quest `record`: running while its owner holds its lock, with the step of its
/// output, waiting for the user as its output says, and otherwise, only with `request.all`, ended
/// as its output says. Without `request.all`, a quest that does not run is read whole only when
/// the end of its output says it waits or cannot tell, and one whose end cannot tell and whose
/// output cannot be read is left out without a warning, since the listing does not hold it.
fn listed_quest(
    sessions: &Sessions,
    record: QuestRecord,
    request: QuestListRequest,
    budget: &mut u64,
) -> Result<Listing, SessionError> {
    let running = match sessions.try_lock_quest(&record.id)? {
        LockAttempt::Gone => return Ok(Listing::Skipped),
        LockAttempt::Busy => true,
        // Free once the lock is dropped here: the outcome is final once nobody holds it, and the
        // lock is never held while the output is read.
        LockAttempt::Acquired(_) => false,
    };
    let only_waiting = !running && !request.all;
    let tail = only_waiting.then(|| tail_waits(sessions, &record.id, budget));
    if matches!(tail, Some(Tail::Ended)) {
        return Ok(Listing::Skipped);
    }
    let mut attempt = LatestAttempt::default();
    let read =
        match sessions.visit_quest_events(&record.id, budget, |kept| attempt.visit(kept.event)) {
            Ok(read) => read,
            // A quest the listing may not hold is not warned about; one whose tail waits is held.
            Err(_) if matches!(tail, Some(Tail::Unknown(_))) => return Ok(Listing::Skipped),
            Err(error) => return Err(error),
        };
    if !read {
        return Ok(Listing::OverBudget(record.id));
    }
    if only_waiting && !attempt.waiting.waits() {
        return Ok(Listing::Skipped);
    }
    let step = step_of(sessions, &record.id, attempt.step.take())?;
    // A running quest's status comes from its lock alone.
    let (outcome, exit_code) = if running {
        (None, None)
    } else {
        let (outcome, exit_code) = attempt.concluded();
        (Some(outcome), exit_code)
    };
    Ok(Listing::Entry(QuestListEntry {
        quest_id: record.id,
        name: record.name.to_string(),
        guild: record.guild,
        profile: record.profile.map(|profile| profile.to_string()),
        step,
        running,
        outcome,
        exit_code,
        started_at: record.started_at,
    }))
}

/// The warning for the quest `id` left out because its record at `path` cannot be used because of
/// `problem`; unless a newer Pandra wrote the record, with the step that removes the quest, which
/// works once no process holds the quest's lock, which the listing does not look at.
fn invalid_record(cx: &Context, id: &QuestId, path: PathBuf, problem: RecordProblem) -> Issue {
    let removable = problem.is_removable();
    let mut issue = warning(SessionError::Invalid { path, problem });
    if removable {
        let id = id.to_string();
        let command = pandra_command(cx, ["quest", "remove", "--force", id.as_str()]);
        issue.message = format!(
            "{}. To remove the quest once no process runs it any more:\n  {}",
            issue.message,
            ShownCommand(command.render())
        );
    }
    issue
}

/// The warning for a quest left out because of `error`: `record_invalid` naming the file that
/// cannot be used, or `io_error` with the system's error.
fn warning(error: SessionError) -> Issue {
    let path = match &error {
        SessionError::Io { path, .. } | SessionError::Invalid { path, .. } => {
            Some(path.to_string_lossy().into_owned())
        }
        _ => None,
    };
    let error = OpError::from(error);
    let code = if error.code() == ErrorCode::RecordInvalid {
        IssueCode::RecordInvalid
    } else {
        IssueCode::IoError
    };
    Issue {
        code,
        message: error.message().to_owned(),
        details: path.map(|path| json!({ "path": path })),
    }
}

/// The error of a guild file that cannot be located; when none is found, with the step that lists
/// the quests of every guild with the options the request was given.
fn not_found(cx: &Context, error: GuildError, request: QuestListRequest) -> OpError {
    let found_none = matches!(error, GuildError::NotFound { .. });
    let error = OpError::from(error);
    if !found_none {
        return error;
    }
    let mut args = vec!["quest", "list"];
    for (given, option) in [
        (request.all, "-a"),
        (request.output.quiet, "-q"),
        (request.output.json, "--json"),
    ] {
        if given {
            args.push(option);
        }
    }
    args.push("--all-guilds");
    error.with_remediation(Remediation {
        command: pandra_command(cx, args),
        needs_user: false,
        description: "list the quests of every guild on the machine".to_owned(),
    })
}
