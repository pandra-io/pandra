//! Running a call's commands: the `pandra` binary that runs the server, in its directory and with
//! its environment variables, at most [`MAX_COMMANDS`] at once.

use std::time::Duration;

use pandra_backend::{ProgramRun, ProgramSpec, StderrTo, run_program};
use pandra_fs::CancelToken;
use pandra_ops::{Context, OpError};
use pandra_package::Untrusted;
use pandra_protocol::ErrorCode;
use tokio::sync::{Semaphore, SemaphorePermit};

use crate::tools::Invocation;

/// The most commands, and in-process task requests counted as several, that work at once.
pub(crate) const MAX_COMMANDS: u32 = 16;

/// The most bytes of a command's standard output the server keeps; a command that prints more is
/// stopped.
pub(crate) const MAX_OUTPUT: usize = 16 * 1024 * 1024;

/// How long a cancelled command's process group has after SIGTERM before it gets SIGKILL: as long
/// as a run's interruption may take.
pub(crate) const STOP_GRACE: Duration = Duration::from_secs(15);

/// How long, once a command has ended, a process it left may hold its output open.
pub(crate) const DRAIN: Duration = Duration::from_secs(5);

/// The slots the calls' commands take, each call all of its slots at once, from its start until
/// its result is made.
#[derive(Debug)]
pub(crate) struct Slots(Semaphore);

impl Slots {
    pub(crate) fn new() -> Self {
        Self(Semaphore::new(
            usize::try_from(MAX_COMMANDS).expect("16 slots fit a usize"),
        ))
    }

    /// `count` slots, taken in one acquisition, so that calls waiting for slots cannot deadlock.
    pub(crate) async fn take(&self, count: u32) -> SemaphorePermit<'_> {
        self.0
            .acquire_many(count)
            .await
            .expect("the server never closes its slots")
    }
}

/// Runs `invocation` until it ends or `cancel` stops it, keeping [`MAX_OUTPUT`] of its standard
/// output; its standard error is the server's own.
///
/// # Errors
///
/// The `io_error` of a command that cannot be started or read.
pub(crate) async fn run(
    cx: &Context,
    invocation: &Invocation,
    cancel: &CancelToken,
) -> Result<ProgramRun, OpError> {
    let spec = ProgramSpec {
        program: cx.pandra_bin().to_owned(),
        args: invocation.args.clone(),
        stdin: invocation.stdin.clone().map(String::into_bytes),
        stderr: StderrTo::Inherit,
        dir: cx.current_dir().to_owned(),
        env: cx.env_vars().to_pairs(),
        keep_stdout: Some(MAX_OUTPUT),
        term_grace: STOP_GRACE,
        drain: DRAIN,
    };
    run_program(&spec, cancel, |_| {}).await.map_err(|error| {
        OpError::new(
            ErrorCode::IoError,
            format!("cannot run pandra: {}", Untrusted(error)),
        )
    })
}
