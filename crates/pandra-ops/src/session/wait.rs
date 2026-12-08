//! `pandra session wait`: waiting until the run that owns a session has ended, and reporting how
//! it ended from the run's record and the events it kept.
//!
//! It reads records and only tries the session's lock, as `pandra ps` does, so a waiting `wait`
//! holds nothing a run needs. The run's record and its kept events are files an agent can write:
//! they are read with the checks of [`Sessions::read_run`] and [`Sessions::kept_events`], and
//! what they hold is only reported.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::time::Duration;

use pandra_protocol::{
    ErrorCode, Issue, IssueCode, Outcome, RunId, RunSkills, SessionId, SessionWaitDocument,
    StreamEvent, Usage,
};
use pandra_state::{LockAttempt, RunRecord, SOCKET_FALLBACK_ROOT, Sessions, is_socket_path};
use tokio::time::Instant;

use super::ancestry::run_and_session;
use super::list::read_only_sessions;
use super::select::{SessionChoice, select_session};
use crate::run::Repeated;
use crate::{Context, OpError};

/// How often the run's record and the session's lock are read while the run runs.
const POLL: Duration = Duration::from_millis(200);

/// What `pandra session wait` waits for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitRequest {
    /// The session, as `resume` names it: a full ID, a name, or an ID prefix.
    pub session: String,
    /// How long to wait at most; `None` waits as long as the run takes.
    pub timeout: Option<Duration>,
}

/// How the run that was waited for ended.
struct End {
    outcome: Option<Outcome>,
    exit_code: Option<i32>,
    usage: Option<Usage>,
    /// The skills of the waited session's conversation as of the run's end.
    skills: Option<RunSkills>,
}

impl End {
    /// The end of a run whose owner released the session without recording one: it died.
    const OWNER_DIED: Self = Self {
        outcome: Some(Outcome::Interrupted),
        exit_code: None,
        usage: None,
        skills: None,
    };

    /// The end its record says, with the skills of `session`'s conversation.
    fn recorded(record: &RunRecord, session: &SessionId) -> Self {
        Self {
            outcome: record.outcome,
            exit_code: record.exit_code,
            usage: Some(record.usage),
            skills: record.skills_of(session).cloned(),
        }
    }
}

/// Waits until the run that owns the session `request` names has ended, or until the timeout,
/// and reports the run. The run is the one that owned the session when the wait started, or else
/// the session's last run.
///
/// # Errors
///
/// The errors of selecting the session as `resume` does, `session_not_found` when the session is
/// removed during the wait, `run_not_found` for a session without a run, `interrupted` when the
/// wait is cancelled, and the errors of reading the session's records.
pub async fn session_wait(
    cx: &Context,
    request: WaitRequest,
) -> Result<SessionWaitDocument, OpError> {
    let record = select_session(cx, &SessionChoice::Named(request.session), Repeated::NONE)?;
    let session = record.id;
    let run = record
        .owner
        .or_else(|| record.runs.last().map(|run| run.run_id))
        .ok_or_else(|| {
            OpError::new(
                ErrorCode::RunNotFound,
                format!("session {session} has no run to wait for"),
            )
        })?;
    wait_for_run(cx, session, run, request.timeout).await
}

/// Waits until the run `run` of the session `session` has ended, or until the timeout, and reports
/// the run as `session wait` does; a timeout of `Some(Duration::ZERO)` looks once.
///
/// # Errors
///
/// `session_not_found` when the session is removed during the wait, `interrupted` when the wait is
/// cancelled, and the errors of reading the session's records.
pub async fn wait_for_run(
    cx: &Context,
    session: SessionId,
    run: RunId,
    timeout: Option<Duration>,
) -> Result<SessionWaitDocument, OpError> {
    let sessions = Sessions::read_only(cx.dirs())?;
    let deadline = Deadline::after(timeout);
    let end = loop {
        if let Some(end) = end_of(&sessions, &session, &run)? {
            break Some(end);
        }
        if !deadline.pause(cx).await? {
            break None;
        }
    };
    Ok(document(&sessions, session, run, end))
}

/// The session the run `run` works on and the run's record, read without creating anything, as
/// `session inspect --run` finds them.
///
/// # Errors
///
/// `session_not_found` when the data directory, the run, or its session does not exist, `io_error`
/// when the data directory cannot be read, and the errors of reading the run's record.
pub fn find_run(cx: &Context, run: &RunId) -> Result<(SessionId, RunRecord), OpError> {
    let Some(sessions) = read_only_sessions(cx)? else {
        return Err(OpError::new(
            ErrorCode::SessionNotFound,
            format!("there is no run {run}"),
        ));
    };
    run_and_session(&sessions, run)
}

/// The end of a wait for at most a timeout, which polls what it waits for.
pub(crate) struct Deadline(Option<Instant>);

impl Deadline {
    /// The end `timeout` from now; a timeout too long for the clock waits as no timeout does.
    pub(crate) fn after(timeout: Option<Duration>) -> Self {
        Self(timeout.and_then(|timeout| Instant::now().checked_add(timeout)))
    }

    /// Waits until the next poll, or until the end when that comes first; `false`, without
    /// waiting, once the end has passed.
    ///
    /// # Errors
    ///
    /// `interrupted` when `cx` is cancelled.
    pub(crate) async fn pause(&self, cx: &Context) -> Result<bool, OpError> {
        let left = self
            .0
            .map(|end| end.saturating_duration_since(Instant::now()));
        if left == Some(Duration::ZERO) {
            return Ok(false);
        }
        pause(cx, left.map_or(POLL, |left| left.min(POLL))).await?;
        Ok(true)
    }
}

/// Waits for `duration`, or fails with `interrupted` when `cx` is cancelled first.
pub(crate) async fn pause(cx: &Context, duration: Duration) -> Result<(), OpError> {
    tokio::select! {
        () = cx.cancel().cancelled() => {}
        () = tokio::time::sleep(duration) => {}
    }
    Ok(cx.cancel().check()?)
}

/// How the run `run` of the session `session` ended, or `None` while it runs, which it does until
/// its owner has released the session.
fn end_of(sessions: &Sessions, session: &SessionId, run: &RunId) -> Result<Option<End>, OpError> {
    let recorded = ended(sessions, run)?;
    // The owner records the run's end before it releases the session, and removes its control
    // socket after, so a command that follows the wait, such as a resume, finds the session free.
    // Read without the lock, which a reader that may not write its file cannot try.
    if let Some(record) = recorded
        .as_ref()
        .filter(|record| socket_gone(sessions, record))
    {
        return Ok(Some(End::recorded(record, session)));
    }
    match sessions.try_lock_session(session)? {
        // A later run holds the session only once the owner of `run` has let it go, after it wrote
        // any end it recorded, which is read again for an end written since the first read.
        LockAttempt::Busy if !is_last(sessions, session, run)? => {
            Ok(Some(end_after(sessions, session, run)?))
        }
        LockAttempt::Busy => Ok(None),
        // Removed after the run recorded its end, as a run without a conversation removes it.
        LockAttempt::Gone => match recorded {
            Some(record) => Ok(Some(End::recorded(&record, session))),
            None => Err(OpError::new(
                ErrorCode::SessionNotFound,
                format!("session {session} was removed while its run was waited for"),
            )),
        },
        // Released at once: the lock only tells whether a process still owns the session.
        LockAttempt::Acquired(_) => Ok(Some(end_after(sessions, session, run)?)),
    }
}

/// How the run `run` of the session `session` ended once its owner let the session go: as its
/// record says, or interrupted when its owner died without recording an end.
fn end_after(sessions: &Sessions, session: &SessionId, run: &RunId) -> Result<End, OpError> {
    Ok(ended(sessions, run)?.map_or(End::OWNER_DIED, |record| End::recorded(&record, session)))
}

/// Whether `run` is the last run that took the session `session`.
fn is_last(sessions: &Sessions, session: &SessionId, run: &RunId) -> Result<bool, OpError> {
    let Some(record) = sessions.read(session)? else {
        return Err(OpError::new(
            ErrorCode::SessionNotFound,
            format!("session {session} was removed while its run was waited for"),
        ));
    };
    Ok(record.runs.last().is_some_and(|last| last.run_id == *run))
}

/// Whether the control socket of the owner of the run of `record` is gone, which the owner removes
/// after it released the run's sessions. A socket the reader cannot look at is not taken as gone:
/// the record is input an agent can write, so only a path where owners put their sockets is looked
/// at, and a path written through another name of the data directory is not one.
fn socket_gone(sessions: &Sessions, record: &RunRecord) -> bool {
    record
        .socket
        .as_deref()
        .map(Path::new)
        .is_some_and(|socket| {
            is_socket_path(sessions.data_dir(), Path::new(SOCKET_FALLBACK_ROOT), socket)
                && fs::symlink_metadata(socket)
                    .is_err_and(|error| error.kind() == ErrorKind::NotFound)
        })
}

/// The record of the run `run`, once it says how the run ended.
fn ended(sessions: &Sessions, run: &RunId) -> Result<Option<RunRecord>, OpError> {
    Ok(sessions
        .read_run(run)?
        .filter(|record| record.ended_at.is_some()))
}

/// The document of the run `run` of the session `session`, which ended as `end`, or runs still.
fn document(
    sessions: &Sessions,
    session: SessionId,
    run: RunId,
    end: Option<End>,
) -> SessionWaitDocument {
    let mut document = SessionWaitDocument {
        schema_version: pandra_protocol::SCHEMA_VERSION.to_owned(),
        session_id: session,
        run_id: run,
        running: end.is_none(),
        outcome: None,
        exit_code: None,
        usage: None,
        skills: None,
        answer: None,
        error: None,
        warnings: Vec::new(),
    };
    let Some(end) = end else {
        return document;
    };
    document.outcome = end.outcome;
    document.exit_code = end.exit_code;
    document.usage = end.usage;
    document.skills = end.skills;
    // What the run kept is its output, so one that cannot be read leaves out only that.
    match sessions.kept_events(&session, &run) {
        Ok(kept) => {
            for event in kept.into_iter().flatten() {
                match event {
                    StreamEvent::Warning(issue) => document.warnings.push(issue),
                    StreamEvent::Answer(answer) => document.answer = Some(answer),
                    StreamEvent::Error(error) => document.error = Some(error),
                    _ => {}
                }
            }
        }
        Err(error) => document.warnings.push(Issue {
            code: IssueCode::RecordInvalid,
            message: format!(
                "the events run {run} kept cannot be read: {}",
                OpError::from(error).message()
            ),
            details: None,
        }),
    }
    document
}
