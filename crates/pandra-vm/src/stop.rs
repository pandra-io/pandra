//! The one rule of when a stop is confirmed, which the machine and the scripted machine both
//! apply.

use crate::error::{StopOutcome, StopReason};

/// The framework's state of a machine, read on the machine's queue.
#[cfg_attr(
    not(target_os = "macos"),
    expect(dead_code, reason = "the states only the framework gives")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FrameworkState {
    Starting,
    Running,
    Stopping,
    Stopped,
    Error,
    /// Any other state, and a read the queue did not answer by the forced stop's deadline.
    Other,
}

/// What came of the framework's forced stop.
#[cfg_attr(
    not(target_os = "macos"),
    expect(
        dead_code,
        reason = "a queue that does not answer, which only the framework's machine has"
    )
)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ForcedStop {
    /// `canStop` was false, so no stop was asked for.
    NotAsked,
    /// The completion handler answered, with the error's message when it gave one.
    Answered(Option<String>),
    /// The queue or the handler did not answer within the forced stop's deadline.
    NoAnswer,
}

/// Whether a stop is confirmed: only when the delegate recorded a stop, the forced stop's handler
/// answered without an error, or the framework reads the state `stopped` or `error`. Anything
/// else leaves a machine that may still run.
pub(crate) fn stop_outcome(
    recorded: Option<&StopReason>,
    forced: &ForcedStop,
    state: FrameworkState,
) -> StopOutcome {
    let confirmed = recorded.is_some()
        || *forced == ForcedStop::Answered(None)
        || matches!(state, FrameworkState::Stopped | FrameworkState::Error);
    if confirmed {
        StopOutcome::Stopped
    } else {
        StopOutcome::Unconfirmed
    }
}
