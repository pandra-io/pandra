//! `pandra session stop`: stopping the run that owns each named session, as `session remove --force`
//! stops it first, and leaving the session as the stopped run leaves it; and asking a run's owner
//! to stop, which both commands and `quest stop` do.

use std::path::Path;

use pandra_backend::Leftover;
use pandra_protocol::{
    ErrorCode, RunId, SCHEMA_VERSION, SessionId, SessionStopDocument, StoppedSession,
};
use pandra_state::{Force, LockAttempt, SOCKET_FALLBACK_ROOT, SessionLock, Sessions};
use serde_json::json;
use tokio::time::{self, Instant};

use super::commands::{Failure, lookup, not_done, parse_selectors};
use super::remove::{
    Locked, RemoveRefusal, STOP_POLL, STOP_WAIT, failed, lock_session, stop_run_leftover,
};
use crate::run::{ControlClient, ControlError};
use crate::{Context, OpError};

/// The sessions `pandra session stop` stops the runs of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopSessionsRequest {
    /// Each a full ID, a name, or an ID prefix.
    pub sessions: Vec<String>,
}

/// Stops the run that owns each session `request` names: every argument is handled, and the ones
/// that could not be stopped are reported together.
///
/// # Errors
///
/// As for [`session_stop_in`].
pub async fn session_stop(
    cx: &Context,
    request: StopSessionsRequest,
) -> Result<SessionStopDocument, OpError> {
    session_stop_in(cx, request, Path::new(SOCKET_FALLBACK_ROOT)).await
}

/// Stops the runs as [`session_stop`] does, reaching the owners whose control sockets fell back to
/// a directory under `fallback_root`.
///
/// # Errors
///
/// `usage_error` for an argument that is no session selector, before anything is stopped. When
/// some run was not stopped, the code of the first failure (`session_not_found`,
/// `session_ambiguous`, `stop_timeout`, ...), with one issue for each, and `details.stopped` with
/// the sessions that were handled.
pub async fn session_stop_in(
    cx: &Context,
    request: StopSessionsRequest,
    fallback_root: &Path,
) -> Result<SessionStopDocument, OpError> {
    let selectors = parse_selectors(&request.sessions)?;
    let sessions = Sessions::open(cx.dirs())?;
    let mut listing = None;
    let mut stopped = Vec::new();
    let mut failures = Vec::new();
    for (argument, selector) in request.sessions.iter().zip(selectors) {
        cx.cancel().check()?;
        let id = match lookup(cx, &mut listing, argument, &selector)? {
            Ok(id) => id,
            Err(failure) => {
                failures.push(failure);
                continue;
            }
        };
        // The lock only waits for the run to release the session; it is dropped at once.
        let (run_id, removed) = match lock_session(&sessions, &id, Force::Yes, fallback_root).await
        {
            Ok(Locked::Session(_lock, Some(run))) => (Some(run), None),
            // No run owns the session; one whose owner died may have left its harness.
            Ok(Locked::Session(_lock, None)) => {
                (stop_last_leftover(cx, &sessions, &id).await, None)
            }
            // The run removed the session as it ended, having never had a conversation.
            Ok(Locked::RemovedByItsRun(removed, run)) => (Some(run), Some(removed)),
            // Held with no owner: a resume before its run, which goes on.
            Err(RemoveRefusal::Busy { run: None }) => (None, None),
            Err(refusal) => {
                failures.push(Failure::of_refusal(argument, refusal));
                continue;
            }
        };
        // The name only labels the line, so a record that cannot be read names none.
        let name = match removed {
            Some(removed) => removed.name,
            None => sessions
                .read(&id)
                .ok()
                .flatten()
                .and_then(|record| record.name),
        };
        stopped.push(StoppedSession {
            session_id: id,
            name,
            run_id,
        });
    }
    if failures.is_empty() {
        return Ok(SessionStopDocument {
            schema_version: SCHEMA_VERSION.to_owned(),
            stopped,
            warnings: Vec::new(),
        });
    }
    Err(not_done(
        "stopped",
        failures,
        Vec::new(),
        json!({ "stopped": stopped }),
    ))
}

/// Stops the harness that the last run of session `id` left running, under the session's lock the
/// caller holds, and gives that run when it stopped one. Only the session's own last run is
/// looked at, never a sharer's, since stopping names one session.
async fn stop_last_leftover(cx: &Context, sessions: &Sessions, id: &SessionId) -> Option<RunId> {
    let last = sessions.read(id).ok().flatten()?.runs.last()?.run_id;
    let run = sessions.read_run(&last).ok().flatten()?;
    (stop_run_leftover(cx.dirs(), &run).await == Leftover::Stopped).then_some(run.id)
}

/// Asks the owner listening on `socket` to stop `run`, waiting for it until `deadline` at the latest;
/// a run the owner no longer has is ending already. `socket` must have passed [`is_socket_path`].
pub(crate) async fn stop_through(
    socket: &Path,
    run: &RunId,
    deadline: Instant,
) -> Result<(), ControlError> {
    let mut client = ControlClient::connect_until(socket, deadline).await?;
    match client.stop(run).await {
        Ok(_) | Err(ControlError::RunNotFound) => Ok(()),
        Err(error) => Err(error),
    }
}

/// Asks the owner listening on `socket` to stop `run`, then tries the lock of the session `id`
/// every 100 ms until it is free, for at most [`STOP_WAIT`] after the owner was asked. An owner
/// that cannot be reached, or does not answer, is tried again while the session's lock is held,
/// for at most [`STOP_WAIT`] too, since an owner that is ending closes its socket before it
/// releases its sessions.
pub(super) async fn stop_and_wait(
    sessions: &Sessions,
    id: &SessionId,
    run: &RunId,
    socket: &Path,
) -> Result<SessionLock, RemoveRefusal> {
    let mut deadline = Instant::now() + STOP_WAIT;
    let mut asked = false;
    loop {
        if !asked {
            match stop_through(socket, run, deadline).await {
                Ok(()) => {
                    asked = true;
                    deadline = Instant::now() + STOP_WAIT;
                }
                Err(ControlError::Unreachable { .. } | ControlError::Timeout) => {}
                Err(error) => return Err(RemoveRefusal::Failed(error.into())),
            }
        }
        match sessions.try_lock_session(id).map_err(failed)? {
            LockAttempt::Acquired(lock) => return Ok(lock),
            LockAttempt::Gone => return Err(RemoveRefusal::NotFound),
            LockAttempt::Busy => {}
        }
        if Instant::now() >= deadline {
            let how = if asked {
                "of being asked to stop"
            } else {
                "while its owner could not be reached"
            };
            return Err(RemoveRefusal::Failed(OpError::new(
                ErrorCode::StopTimeout,
                format!(
                    "run {run} did not release session {id} within {} seconds {how}",
                    STOP_WAIT.as_secs()
                ),
            )));
        }
        time::sleep(STOP_POLL).await;
    }
}
