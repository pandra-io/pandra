//! Selecting the session a resume continues, by name or ID, as the most recently active one, or
//! from a list on the terminal, and taking its lock for the resume.
//!
//! A session another process uses is never resumed and never traded for another one: the command
//! fails naming it, and the person decides what to do.

use std::path::Path;

use pandra_package::{Escaped, ShownCommand};
use pandra_protocol::{Backend, CommandLine, ErrorCode, SessionId, SessionSelector, SessionState};
use pandra_state::{LockAttempt, Resource, SessionLock, SessionRecord, Sessions, WorkspaceKind};
use serde_json::json;

use super::commands::summarize;
use super::list::{
    SESSION_COLUMNS, SESSION_CUTTABLE, find_session, list_sessions, no_match, session_cells,
};
use crate::remedy::pandra_command;
use crate::run::Repeated;
use crate::{Answer, Choice, Context, Interaction, OpError, Question, Remediation, Selection};

/// Which session a resume continues.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionChoice {
    /// The session an argument names: a full ID, a name, or an ID prefix.
    Named(String),
    /// The most recently active session in scope, in any state (`--last`).
    Last {
        /// Which workspaces to consider, as in the picker.
        scope: PickScope,
    },
    /// One picked from a list of the sessions that can be resumed, on the terminal.
    Pick {
        /// Which of them the list shows.
        scope: PickScope,
    },
}

/// Which workspaces the picker and `--last` consider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickScope {
    /// Those whose workspace is the current directory, and those with a workspace Pandra
    /// generated, worktrees included.
    CurrentDirectory,
    /// Every one (`--all`).
    All,
}

/// Finds the session `choice` names among the sessions, each in its derived state.
///
/// A named session is returned in any state, since taking it says what is wrong with it. `--last`
/// takes the most recently active session in scope, and fails naming it when it is not idle. The picker
/// asks on the terminal, and needs a session named instead when nobody can be asked.
///
/// # Errors
///
/// `usage_error` for an argument that is no session selector; `session_not_found` and
/// `session_ambiguous` as [`find_session`] reports them, and `session_not_found` when `--last`
/// or the picker has no session to offer; `session_busy`, `session_unavailable`, or
/// `session_removing` when the most recently active session is in that state, with the step that
/// resumes the newest idle session when there is one; `session_required` when the picker cannot
/// ask; `interrupted` when the picker is cancelled; `record_invalid` and `io_error` for the record
/// and lock of a session named by its full ID; and the errors of [`list_sessions`] otherwise. A
/// step that resumes another session, and the command the picker's refusal names, repeat what
/// `repeated` gives of the resume.
pub(crate) fn select_session(
    cx: &Context,
    choice: &SessionChoice,
    repeated: Repeated,
) -> Result<SessionRecord, OpError> {
    match choice {
        SessionChoice::Named(argument) => match SessionSelector::parse(argument)? {
            SessionSelector::Id(id) => by_id(cx, id),
            selector => Ok(find_session(&list_sessions(cx)?, &selector)?.clone()),
        },
        SessionChoice::Last { scope } => last(cx, &list_sessions(cx)?.sessions, *scope, repeated),
        SessionChoice::Pick { scope } => pick(cx, &list_sessions(cx)?.sessions, *scope, repeated),
    }
}

/// The session the full ID `id` names, in its derived state. Only its own record and lock are
/// read, so another session whose record or lock cannot be read does not stop it, as it stops a
/// listing.
fn by_id(cx: &Context, id: SessionId) -> Result<SessionRecord, OpError> {
    let sessions = cx.sessions()?;
    let mut record = sessions
        .read(&id)?
        .ok_or_else(|| no_match(&SessionSelector::Id(id), &[]))?;
    record.state = sessions.effective_state(&record)?;
    Ok(record)
}

/// How messages name the session of `record`: its name, or its short ID.
pub(crate) fn session_label(record: &SessionRecord) -> String {
    record
        .name
        .as_ref()
        .map_or_else(|| record.id.short(), ToString::to_string)
}

/// How steps select the session of `record`: its name, or its full ID, since a short ID can be
/// another session's name, which a selector takes first, and a name of the full ID's shape is
/// read as that ID.
pub(crate) fn session_selector(record: &SessionRecord) -> String {
    match &record.name {
        Some(name) if name.as_str().parse::<SessionId>().is_err() => name.to_string(),
        _ => record.id.to_string(),
    }
}

/// Why the session of `record`, which is unavailable, cannot be resumed. Only a resume can lose a
/// conversation the harness had, so a session with one run never had one to resume.
pub(crate) fn unavailable_reason(record: &SessionRecord) -> &'static str {
    if record.runs.len() > 1 {
        "the harness no longer has its conversation"
    } else {
        "it ended before the harness started a conversation"
    }
}

/// The step that removes the unavailable session of `record`, which frees its name.
fn remove_unavailable(cx: &Context, record: &SessionRecord) -> Remediation {
    Remediation {
        command: pandra_command(cx, ["session", "remove", &session_selector(record)]),
        needs_user: true,
        description: "remove the session, which cannot be resumed".to_owned(),
    }
}

/// The `session_unavailable` error for the session of `record`, which `subject` names: why it
/// cannot be resumed, its ID and state, and the step that removes it.
pub(crate) fn unavailable_error(cx: &Context, record: &SessionRecord, subject: &str) -> OpError {
    let why = format!("cannot be resumed: {}", unavailable_reason(record));
    refused_session(
        cx,
        record,
        &format!("{subject} {why}"),
        SessionState::Unavailable,
    )
}

/// The `session_unavailable` error for the session of `record`, which records no conversation:
/// the harness ended before it started one.
pub(crate) fn no_conversation(cx: &Context, record: &SessionRecord) -> OpError {
    let message = format!(
        "session {} records no conversation to resume: it ended before the harness started a conversation",
        record.id
    );
    refused_session(cx, record, &message, record.state)
}

/// A `session_unavailable` error with `message`, the session's ID and `state`, and the step that
/// removes it.
fn refused_session(
    cx: &Context,
    record: &SessionRecord,
    message: &str,
    state: SessionState,
) -> OpError {
    OpError::new(ErrorCode::SessionUnavailable, message)
        .with_details(json!({ "session_id": record.id, "state": state }))
        .with_remediation(remove_unavailable(cx, record))
}

/// The most recently active of `sessions` in `scope`, ordered newest first, when it is idle.
fn last(
    cx: &Context,
    sessions: &[SessionRecord],
    scope: PickScope,
    repeated: Repeated,
) -> Result<SessionRecord, OpError> {
    let current_dir = cx.canonical_current_dir();
    let mut candidates = sessions
        .iter()
        .filter(|record| listed(record, scope, &current_dir));
    let Some(newest) = candidates.next() else {
        if scope == PickScope::CurrentDirectory && !sessions.is_empty() {
            return Err(OpError::new(
                ErrorCode::SessionNotFound,
                "there is no session to resume in the current directory or a generated workspace",
            )
            .with_remediation(Remediation {
                command: pandra_command(
                    cx,
                    ["resume", "--last", "--all"]
                        .into_iter()
                        .chain(repeated.args())
                        .chain(["--prompt", "..."]),
                ),
                needs_user: false,
                description: repeated.describe(
                    "resume the most recently active session in any directory",
                    "dry-run the resume of the most recently active session in any directory",
                ),
            }));
        }
        return Err(OpError::new(
            ErrorCode::SessionNotFound,
            "there is no session to resume; `pandra run` starts one",
        ));
    };
    let subject = format!("the most recently active session, {},", newest.id);
    let refused = |code: ErrorCode, why: &str| {
        OpError::new(code, format!("{subject} {why}"))
            .with_details(json!({ "session_id": newest.id, "state": newest.state }))
    };
    let error = match newest.state {
        SessionState::Idle => return Ok(newest.clone()),
        SessionState::Active | SessionState::Creating => match newest.owner {
            Some(run) => refused(ErrorCode::SessionBusy, &format!("is in use by run {run}")),
            None => refused(ErrorCode::SessionBusy, "is in use by another run"),
        },
        SessionState::Unavailable => unavailable_error(cx, newest, &subject),
        SessionState::Removing => refused(ErrorCode::SessionRemoving, "is being removed"),
    };
    let Some(idle) = candidates.find(|record| record.state == SessionState::Idle) else {
        return Err(error);
    };
    let id = idle.id.to_string();
    let resume = pandra_command(
        cx,
        ["resume", id.as_str()]
            .into_iter()
            .chain(repeated.args())
            .chain(["--prompt", "..."]),
    );
    // An unavailable session's step removes it, and resuming another is another way, which the
    // message names rather than a step after the removal.
    if newest.state == SessionState::Unavailable {
        let message = format!(
            "{}; `{}` {} the newest session that can be resumed",
            error.message(),
            ShownCommand(resume.render()),
            repeated.describe("resumes", "plans the resume of")
        );
        return Err(error.with_message(message));
    }
    Err(error.with_remediation(Remediation {
        command: resume,
        needs_user: false,
        description: repeated.describe(
            "resume the newest session that can be resumed",
            "dry-run the resume of the newest session that can be resumed",
        ),
    }))
}

/// Asks the person to pick one of the idle `sessions` in `scope`, listed newest first with the
/// cells of `pandra ps`.
fn pick(
    cx: &Context,
    sessions: &[SessionRecord],
    scope: PickScope,
    repeated: Repeated,
) -> Result<SessionRecord, OpError> {
    if cx.interaction() == Interaction::NonInteractive {
        // Resuming the most recently active session is another way, which the message names.
        return Err(OpError::new(
            ErrorCode::SessionRequired,
            format!(
                "no session was named, and nobody can be asked to pick one; `{}` {} the most recently active session",
                ShownCommand(pandra_command(
                    cx,
                    ["resume", "--last"]
                        .into_iter()
                        .chain(repeated.args())
                        .chain(["--prompt", "..."])
                )
                .render()),
                repeated.describe("resumes", "plans the resume of")
            ),
        )
        .with_remediation(ps_step()));
    }
    let current_dir = cx.canonical_current_dir();
    let candidates: Vec<&SessionRecord> = sessions
        .iter()
        .filter(|record| record.state == SessionState::Idle && listed(record, scope, &current_dir))
        .collect();
    if candidates.is_empty() {
        let message = match scope {
            PickScope::CurrentDirectory => format!(
                "no idle session has its workspace in {} or a generated one; --all lists every idle session",
                Escaped(current_dir.display())
            ),
            PickScope::All => "no session is idle".to_owned(),
        };
        return Err(OpError::new(ErrorCode::SessionNotFound, message).with_remediation(ps_step()));
    }
    let store = cx.sessions()?;
    let now = cx.clock().now();
    let choices = candidates
        .iter()
        .map(|record| {
            Ok(Choice {
                cells: session_cells(&summarize(&store, record)?, now).to_vec(),
            })
        })
        .collect::<Result<Vec<_>, OpError>>()?;
    let question = Question::Select {
        message: "Select a session to resume".to_owned(),
        header: SESSION_COLUMNS.map(str::to_owned).to_vec(),
        choices,
        selection: Selection::One,
        cuttable: SESSION_CUTTABLE.to_vec(),
        checked: Vec::new(),
        kept: 0,
    };
    let answer = cx.prompter().ask(&question)?;
    let chosen = match &answer {
        Answer::Cancelled | Answer::Back => {
            return Err(OpError::new(
                ErrorCode::Interrupted,
                "cancelled; no session was resumed",
            ));
        }
        Answer::Selected(rows) => match rows.as_slice() {
            [row] => candidates.get(*row),
            _ => None,
        },
        Answer::Yes | Answer::No | Answer::Text(_) => None,
    };
    Ok((*chosen.expect("a Select One answer is one listed row")).clone())
}

/// Whether the picker lists the session of `record` in `scope`, given the canonical current
/// directory.
fn listed(record: &SessionRecord, scope: PickScope, current_dir: &Path) -> bool {
    match (scope, &record.workspace.kind) {
        (PickScope::All, _) | (_, WorkspaceKind::Generated | WorkspaceKind::Worktree(_)) => true,
        (PickScope::CurrentDirectory, WorkspaceKind::External) => {
            Path::new(&record.workspace.path) == current_dir
        }
    }
}

/// Takes the lock of the session of `record` for a resume.
///
/// # Errors
///
/// `session_not_found` when the session is gone; `session_busy` naming the run that owns the
/// session when its lock is held; `record_invalid` and `io_error` for the record and the lock.
pub(crate) fn lock_for_resume(
    cx: &Context,
    record: &SessionRecord,
) -> Result<SessionLock, OpError> {
    let sessions = Sessions::open(cx.dirs())?;
    let id = record.id;
    match sessions.try_lock_session(&id)? {
        LockAttempt::Acquired(lock) => Ok(lock),
        LockAttempt::Gone => Err(not_found(&id)),
        LockAttempt::Busy => match sessions.read(&id)? {
            Some(current) => {
                let message = match current.owner {
                    Some(run) => format!("session {id} is in use by run {run}"),
                    None => format!("session {id} is in use by another run"),
                };
                Err(OpError::new(ErrorCode::SessionBusy, message)
                    .with_details(json!({ "session_id": id, "run": current.owner })))
            }
            None => Err(not_found(&id)),
        },
    }
}

/// Refuses to resume the session of `record` while another run holds the harness home it shares
/// with other sessions, naming the session that run works with, so nothing opens on a home in
/// use. The home's lock is only tried here; the run takes it again when it prepares the home. A
/// VM session's home lock guards its disk, which this process also keeps after a stop its machine
/// did not confirm.
///
/// # Errors
///
/// `session_busy` when the home is in use, `vm_disk_busy` for a VM session, and `io_error` when
/// its lock cannot be tried or the records cannot be listed.
pub(crate) fn check_home_free(cx: &Context, record: &SessionRecord) -> Result<(), OpError> {
    let sessions = Sessions::open(cx.dirs())?;
    if sessions.try_lock_home(record.home_id())?.is_some() {
        return Ok(());
    }
    let id = record.id;
    // A record still names the owner of a run that died; only a held lock is in use now.
    let holder = sessions
        .sharing(record, Resource::Home)?
        .into_iter()
        .filter(|other| matches!(sessions.try_lock_session(&other.id), Ok(LockAttempt::Busy)))
        .find_map(|other| Some((other.id, other.owner?)));
    // A VM session's home lock guards its disk, which is what another run would boot.
    let on_vm = record.backend() == Backend::Vm;
    let error = match (holder, on_vm) {
        (Some((other, run)), false) => OpError::new(
            ErrorCode::SessionBusy,
            format!(
                "session {id} shares its harness home with session {other}, which is in use by run {run}"
            ),
        )
        .with_details(json!({ "session_id": id, "run": run, "shared_with": other })),
        (Some((other, run)), true) => OpError::new(
            ErrorCode::VmDiskBusy,
            format!("the VM disk of session {id} is in use by run {run} of session {other}"),
        )
        .with_details(json!({ "session_id": id, "run": run, "shared_with": other })),
        (None, false) => OpError::new(
            ErrorCode::SessionBusy,
            format!("the harness home of session {id} is in use by another run"),
        )
        .with_details(json!({ "session_id": id, "run": null })),
        (None, true) => OpError::new(
            ErrorCode::VmDiskBusy,
            format!("the VM disk of session {id} is in use by another run"),
        )
        .with_details(json!({ "session_id": id, "run": null })),
    };
    Err(error.with_remediation(ps_step()))
}

/// The error for a session that was removed since it was selected.
fn not_found(id: &SessionId) -> OpError {
    OpError::new(
        ErrorCode::SessionNotFound,
        format!("session {id} no longer exists"),
    )
}

/// The step that lists every session.
pub(crate) fn ps_step() -> Remediation {
    Remediation {
        command: CommandLine::new(["pandra", "ps", "-a"]),
        needs_user: false,
        description: "list every session".to_owned(),
    }
}

#[cfg(test)]
mod tests;
