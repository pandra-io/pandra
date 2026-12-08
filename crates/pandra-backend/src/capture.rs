//! Running a program briefly for what it prints, such as `claude --version`, with a time limit and
//! a limit on what is kept.

use std::ffi::OsString;
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use pandra_fs::{GroupChild, read_head};
use tokio::process::Command;

use crate::launch::{BackendError, ExitStatus, io_error};

/// A program to capture.
#[derive(Clone, PartialEq, Eq)]
pub struct CaptureSpec {
    /// The program.
    pub program: PathBuf,
    /// Its arguments.
    pub args: Vec<OsString>,
    /// Its whole environment.
    pub env: Vec<(OsString, OsString)>,
    /// Its working directory; `None` keeps Pandra's.
    pub dir: Option<PathBuf>,
    /// How long it may run before it and its process group are killed.
    pub timeout: Duration,
    /// The most bytes of its standard output that are kept; the rest is read and discarded.
    pub max_output: usize,
}

/// Shows the environment by variable name only: values can be credentials.
impl fmt::Debug for CaptureSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let env: Vec<&OsString> = self.env.iter().map(|(name, _)| name).collect();
        f.debug_struct("CaptureSpec")
            .field("program", &self.program)
            .field("args", &self.args)
            .field("env", &env)
            .field("dir", &self.dir)
            .field("timeout", &self.timeout)
            .field("max_output", &self.max_output)
            .finish()
    }
}

/// What a captured program printed and how it ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Captured {
    /// How it ended.
    pub status: ExitStatus,
    /// The start of its standard output, at most [`CaptureSpec::max_output`] bytes.
    pub stdout: Vec<u8>,
    /// Whether it printed more than [`CaptureSpec::max_output`] bytes, whatever its status: a
    /// program can exit 0 before a bounded capture's signal reaches it.
    pub overflowed: bool,
}

/// Runs the program of `spec` with no input, in a process group of its own, and waits for its
/// output to end and for its exit.
///
/// Its standard error is discarded. At the time limit, or when the returned future is dropped
/// before the program ended, its process group is killed.
///
/// # Errors
///
/// [`BackendError::Spawn`] when the program cannot be started, [`BackendError::Timeout`] when it
/// has not ended within the limit, and [`BackendError::Io`] when its output cannot be read.
///
/// # Panics
///
/// When called outside a tokio runtime.
pub async fn capture(spec: &CaptureSpec) -> Result<Captured, BackendError> {
    run(spec, Overflow::Drain).await
}

/// Runs the program of `spec` as [`capture`] does, except that a byte of standard output past
/// [`CaptureSpec::max_output`] kills its process group at once, so a program that prints without
/// end is stopped there rather than at the time limit; such a program ends by the signal, unless
/// it exited first, and [`Captured::overflowed`] says so either way.
///
/// # Errors
///
/// As [`capture`].
///
/// # Panics
///
/// When called outside a tokio runtime.
pub async fn capture_bounded(spec: &CaptureSpec) -> Result<Captured, BackendError> {
    run(spec, Overflow::Kill).await
}

/// What a capture does with standard output past its limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Overflow {
    /// Reads and discards it until the program ends.
    Drain,
    /// Kills the program's process group.
    Kill,
}

async fn run(spec: &CaptureSpec, overflow: Overflow) -> Result<Captured, BackendError> {
    let mut command = Command::new(&spec.program);
    command
        .args(&spec.args)
        .env_clear()
        .envs(spec.env.iter().map(|(name, value)| (name, value)))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(dir) = &spec.dir {
        command.current_dir(dir);
    }
    let mut child = GroupChild::spawn(&mut command).map_err(|source| BackendError::Spawn {
        program: spec.program.clone(),
        source,
    })?;
    let mut stdout = child
        .child_mut()
        .stdout
        .take()
        .expect("the output is piped");
    let finished = tokio::time::timeout(spec.timeout, async {
        let max = u64::try_from(spec.max_output).unwrap_or(u64::MAX);
        let (kept, overflowed) = read_head(&mut stdout, max).await?;
        if overflowed {
            match overflow {
                // A program that prints more is never blocked on a full pipe.
                Overflow::Drain => {
                    tokio::io::copy(&mut stdout, &mut tokio::io::sink()).await?;
                }
                Overflow::Kill => child.kill_group(),
            }
        }
        let status = child.child_mut().wait().await?;
        io::Result::Ok((kept, status, overflowed))
    })
    .await;
    match finished {
        Ok(Ok((stdout, status, overflowed))) => Ok(Captured {
            status: ExitStatus::from_std(status),
            stdout,
            overflowed,
        }),
        Ok(Err(source)) => Err(io_error("read the program's output")(source)),
        Err(_) => {
            child
                .kill_and_reap()
                .await
                .map_err(io_error("wait for the program"))?;
            Err(BackendError::Timeout {
                limit: spec.timeout,
            })
        }
    }
}
