//! `pandra session send`: handing a message to the headless run that owns a session, through
//! its owner's control socket.
//!
//! The session is selected as `session wait` selects it, and its owner is reached as `session
//! stop` reaches it: through the socket the run's record names, which is input an agent can
//! write, so only a path where owners put their sockets is connected to.

use std::path::Path;

use pandra_package::Untrusted;
use pandra_protocol::{
    ErrorCode, MESSAGE_MAX, Origin, RunId, SCHEMA_VERSION, SessionSendDocument, SessionState,
};
use pandra_state::{LockAttempt, SOCKET_FALLBACK_ROOT, SessionRecord, Sessions};

use super::ancestry::{calling_run_id, parent_not_found};
use super::remove::owner_socket;
use super::select::{SessionChoice, select_session};
use crate::remedy::pandra_command;
use crate::run::Repeated;
use crate::run::{ControlClient, ControlError, ResumePrompt};
use crate::{Context, OpError, Remediation};

/// What `pandra session send` sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendRequest {
    /// The session, as `resume` names it: a full ID, a name, or an ID prefix.
    pub session: String,
    /// The message, from `--prompt`, or standard input for `--prompt -`.
    pub text: ResumePrompt,
}

/// Hands the message of `request` to the run that owns its session and returns once the harness
/// took it.
///
/// # Errors
///
/// `usage_error` for a message that is empty, longer than 131072 bytes, or not UTF-8;
/// `preflight_failed` when `PANDRA_RUN_ID` is not a run ID; the errors of selecting the session
/// as `resume` does; `session_not_running` when no running run owns it, with a step that resumes
/// an idle session with the message; `session_not_headless`, `harness_failed`,
/// `prompt_is_command`, `send_timeout`, and `send_unconfirmed` as the run answers;
/// `path_invalid` for a run record whose socket is not where owners put theirs.
pub async fn session_send(
    cx: &Context,
    request: SendRequest,
) -> Result<SessionSendDocument, OpError> {
    session_send_in(cx, request, Path::new(SOCKET_FALLBACK_ROOT)).await
}

/// Sends as [`session_send`] does, with owners' fallback socket directory under
/// `fallback_root`, as [`RunOwner::start_in`](crate::RunOwner::start_in) puts it for tests.
///
/// # Errors
///
/// As for [`session_send`].
pub async fn session_send_in(
    cx: &Context,
    request: SendRequest,
    fallback_root: &Path,
) -> Result<SessionSendDocument, OpError> {
    // Checked before anything is read or connected to.
    let text = message_text(request.text)?;
    let from_run = sending_run(cx)?;
    let record = select_session(cx, &SessionChoice::Named(request.session), Repeated::NONE)?;
    let sessions = Sessions::open(cx.dirs())?;
    let Some(run) = running_owner(&sessions, &record)? else {
        return Err(not_running(cx, &reread(&sessions, &record)));
    };
    let socket = owner_socket(&sessions, &run, fallback_root)?;
    let mut client = match ControlClient::connect(&socket).await {
        Ok(client) => client,
        Err(error) => return Err(unreached(cx, &sessions, &record, &run, error)),
    };
    match client.send(&run, &text, from_run).await {
        Ok(()) => Ok(SessionSendDocument {
            schema_version: SCHEMA_VERSION.to_owned(),
            session_id: record.id,
            name: record.name,
            run_id: run,
            warnings: Vec::new(),
        }),
        // Not written: the owner may have ended as the request went out.
        Err(error @ ControlError::Unreachable { .. }) => {
            Err(unreached(cx, &sessions, &record, &run, error))
        }
        Err(error) => Err(refused(cx, &sessions, &record, &run, error)),
    }
}

/// The error for an owner of `run` that could not be reached as `error` says before the request
/// was written: an owner that ended, or died with its record naming it, since the selection is
/// `session_not_running`, from the record as it is now, and a session removed since is
/// `session_not_found`; otherwise `error` stands.
fn unreached(
    cx: &Context,
    sessions: &Sessions,
    record: &SessionRecord,
    run: &RunId,
    error: ControlError,
) -> OpError {
    match running_owner(sessions, record) {
        Ok(Some(owner)) if owner == *run => error.into(),
        Ok(_) => not_running(cx, &reread(sessions, record)),
        Err(error) => error,
    }
}

/// The message as text: the text given, or standard input, which must be UTF-8.
fn message_text(text: ResumePrompt) -> Result<String, OpError> {
    let text = match text {
        ResumePrompt::Text(text) => text,
        // Read only up to one byte past the bound, so a longer input may end in the middle of a
        // character: its size is checked before its encoding, and its full length is unknown.
        ResumePrompt::Stdin(bytes) if bytes.len() > MESSAGE_MAX => {
            return Err(OpError::new(
                ErrorCode::UsageError,
                format!("a message has at most {MESSAGE_MAX} bytes; standard input has more"),
            ));
        }
        ResumePrompt::Stdin(bytes) => String::from_utf8(bytes).map_err(|_| {
            OpError::new(
                ErrorCode::UsageError,
                "the message read from standard input is not UTF-8",
            )
        })?,
    };
    if text.is_empty() || text.len() > MESSAGE_MAX {
        return Err(OpError::new(
            ErrorCode::UsageError,
            format!(
                "a message has 1 to {MESSAGE_MAX} bytes; this one has {}",
                text.len()
            ),
        ));
    }
    Ok(text)
}

/// The run this invocation was started in, from `PANDRA_RUN_ID`, whose agent sends the message;
/// `None` outside every run. Its record is not read: the mark needs only its ID.
fn sending_run(cx: &Context) -> Result<Option<RunId>, OpError> {
    let reason = match calling_run_id(cx) {
        Ok(run) => return Ok(run),
        Err(reason) => reason,
    };
    let refused = parent_not_found(reason);
    Err(
        OpError::new(ErrorCode::PreflightFailed, refused.issue.message.clone())
            .with_issues([refused.issue])
            .with_remediations(refused.remediation),
    )
}

/// The run that owns `record`'s session while it runs, from the session's lock and the record
/// as it is now; `None` when no process holds the lock or the record names no owner.
///
/// # Errors
///
/// `session_not_found` when the session was removed, and the errors of reading the lock.
fn running_owner(sessions: &Sessions, record: &SessionRecord) -> Result<Option<RunId>, OpError> {
    match sessions.try_lock_session(&record.id)? {
        // Released at once: the lock only tells whether a process still owns the session.
        LockAttempt::Acquired(_) => Ok(None),
        LockAttempt::Gone => Err(OpError::new(
            ErrorCode::SessionNotFound,
            format!("session {} was removed", record.id),
        )),
        LockAttempt::Busy => Ok(reread(sessions, record).owner),
    }
}

/// The session's record as it is now, or `record` when it cannot be read.
fn reread(sessions: &Sessions, record: &SessionRecord) -> SessionRecord {
    sessions
        .read(&record.id)
        .ok()
        .flatten()
        .unwrap_or_else(|| record.clone())
}

/// The error for a session that no running run owns: an idle one can be resumed with the
/// message.
fn not_running(cx: &Context, record: &SessionRecord) -> OpError {
    let error = OpError::new(
        ErrorCode::SessionNotRunning,
        format!(
            "session {} takes no message: no run works on it, or its run is stopping or has ended its last turn",
            record.id
        ),
    );
    if record.state != SessionState::Idle {
        return error;
    }
    let id = record.id.to_string();
    error.with_remediation(Remediation {
        command: pandra_command(cx, ["resume", id.as_str(), "--prompt", "-"]),
        needs_user: false,
        description: "resume the session with the message, on standard input".to_owned(),
    })
}

/// The error for a message the run of `record`'s session, `run`, did not take as `error` says.
fn refused(
    cx: &Context,
    sessions: &Sessions,
    record: &SessionRecord,
    run: &RunId,
    error: ControlError,
) -> OpError {
    match error {
        ControlError::RunNotFound => not_running(cx, &reread(sessions, record)),
        ControlError::NotHeadless => OpError::new(
            ErrorCode::SessionNotHeadless,
            format!(
                "run {run} is a TUI run or an ACP endpoint, which takes no message: in a TUI the user types into the harness, and an ACP client sends every prompt itself"
            ),
        ),
        ControlError::HarnessRefused(reason) => OpError::new(
            ErrorCode::HarnessFailed,
            format!("the harness refused the message: {}", Untrusted(&reason)),
        )
        .with_origin(Origin::Harness),
        ControlError::PromptIsCommand(reason) => OpError::new(
            ErrorCode::PromptIsCommand,
            format!("the run did not send the message: {}", Untrusted(&reason)),
        ),
        ControlError::NotTaken => OpError::new(
            ErrorCode::SendTimeout,
            format!(
                "run {run} did not begin handing the message to its harness within 60 seconds, so it dropped the message unsent; sending it again is safe"
            ),
        ),
        ControlError::Unconfirmed => {
            let id = record.id.to_string();
            OpError::new(
                ErrorCode::SendUnconfirmed,
                format!(
                    "run {run} may have handed the message to its harness, and no answer came, so the harness may hold it; check whether the agent read it before you send it again"
                ),
            )
            .with_remediation(Remediation {
                command: pandra_command(cx, ["logs", id.as_str()]),
                needs_user: false,
                description: "show whether the agent read the message".to_owned(),
            })
        }
        other => other.into(),
    }
}
