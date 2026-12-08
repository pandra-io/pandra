//! The frontend's part of `--detach`: moving a run's or a quest's owner away from the command
//! that started it, once it has started. Only the frontend knows the process's streams, so ops
//! only calls it.

use std::fmt;
use std::fs::File;
use std::io;

use pandra_protocol::{QuestStarted, SessionStarted};

/// Moves the process that owns a run away from the command that started it, once the run has
/// started.
pub trait Detacher: Send + Sync + fmt::Debug {
    /// Detaches the owner of what `started` reports, with `stderr` as its standard error from
    /// then on.
    ///
    /// # Errors
    ///
    /// [`DetachError::CommandGone`] when the command waiting for the hand-over has ended, and
    /// [`DetachError::Failed`] when the owner could not leave the command's process group and
    /// session, move its standard streams, or tell the command that the run has started.
    fn detach(&self, started: Started<'_>, stderr: File) -> Result<(), DetachError>;
}

/// What has started, which the command waiting for the hand-over reports.
#[derive(Debug, Clone, Copy)]
pub enum Started<'a> {
    /// A run, with the fields of its `session` event.
    Run(&'a SessionStarted),
    /// A quest, with the fields of its `quest` event.
    Quest(&'a QuestStarted),
}

impl Started<'_> {
    /// What the error of a failed hand-over says cannot be detached.
    pub(crate) fn noun(&self) -> &'static str {
        match self {
            Started::Run(_) => "run",
            Started::Quest(_) => "quest",
        }
    }
}

/// Why a hand-over did not happen.
#[derive(Debug, thiserror::Error)]
pub enum DetachError {
    /// The command waiting for the hand-over has ended, so nobody learns that the run started.
    #[error("the command that started it has ended")]
    CommandGone,
    /// The owner could not leave the command's process group and session, move its standard
    /// streams, or tell the command that the run has started; the operating system's error is
    /// the source.
    #[error("cannot leave the command that started it")]
    Failed(#[from] io::Error),
}
