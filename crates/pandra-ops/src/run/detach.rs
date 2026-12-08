//! Handing a run over to the frontend at its `session` event, for `--detach`: the frontend moves
//! the owner's process and standard streams away from the command that started it, and tells
//! that command the run has started. Only the frontend knows the process's streams, so ops only
//! calls it.

use std::fs::File;

use pandra_fs::error_chain;
use pandra_protocol::{ErrorCode, QuestStarted, RunId, SessionStarted};
use serde_json::{Value, json};

use crate::detacher::{DetachError, Started};
use crate::{Context, OpError, open_quest_lines};

/// Hands the run `run`, whose session `started` reports, over to the context's detacher, with a
/// new file of the run for the owner's standard error. Without a detacher it does nothing.
///
/// # Errors
///
/// `detach_failed`, naming the session and the run, when the file cannot be created or the
/// detacher failed, and `interrupted` when the run was cancelled before the hand-over or the
/// command waiting for it has ended.
pub(super) fn hand_over(
    cx: &Context,
    started: &SessionStarted,
    run: &RunId,
) -> Result<(), OpError> {
    let details = json!({
        "session_id": started.session_id,
        "run_id": run,
    });
    hand_over_with(cx, Started::Run(started), &details, || {
        Ok(cx
            .sessions()
            .and_then(|sessions| sessions.create_owner_stderr(&started.session_id, run))?)
    })
}

/// Hands the quest `started` reports over to the context's detacher, with the quest's lines file
/// for the owner's standard error. Without a detacher it does nothing.
///
/// # Errors
///
/// As for [`hand_over`], with `detach_failed` naming the quest.
pub(crate) fn hand_over_quest(cx: &Context, started: &QuestStarted) -> Result<(), OpError> {
    hand_over_with(
        cx,
        Started::Quest(started),
        &json!({ "quest_id": started.id }),
        || open_quest_lines(cx.dirs(), &started.id),
    )
}

/// Hands what `started` reports over to the context's detacher, with the file `stderr` opens for
/// the owner's standard error; a failure is `detach_failed` with `details`.
fn hand_over_with(
    cx: &Context,
    started: Started<'_>,
    details: &Value,
    stderr: impl FnOnce() -> Result<File, OpError>,
) -> Result<(), OpError> {
    let Some(detacher) = cx.detacher() else {
        return Ok(());
    };
    // A command interrupted before the hand-over starts no detached owner.
    cx.cancel().check()?;
    let noun = started.noun();
    let failed = |message: String| {
        OpError::new(ErrorCode::DetachFailed, message).with_details(details.clone())
    };
    let stderr = stderr()
        .map_err(|error| failed(format!("cannot detach the {noun}: {}", error.message())))?;
    // Opening the file can wait on the filesystem, during which the run may have been cancelled.
    cx.cancel().check()?;
    detacher
        .detach(started, stderr)
        .map_err(|error| match error {
            DetachError::CommandGone => OpError::new(
                ErrorCode::Interrupted,
                format!("the command that started the {noun} has ended"),
            ),
            DetachError::Failed(source) => failed(format!(
                "cannot detach the {noun} from the command that started it: {}",
                error_chain(&source)
            )),
        })
}
