//! Running a program briefly for what it prints, such as `claude --version`, with a time limit and
//! a limit on what is kept.

use std::ffi::OsString;
use std::fmt;
use std::io;
use std::mem;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use pandra_fs::{CancelToken, GroupChild, read_head};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::Command;
use tokio::time::{Instant, sleep_until};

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

/// How a [`capture_until`] ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Until {
    /// A line of standard output was the answer: that line, without its line break.
    Answered(Vec<u8>),
    /// The program's output ended and it exited without an answer.
    Ended {
        /// How it exited.
        status: ExitStatus,
    },
    /// It printed more than [`CaptureSpec::max_output`] bytes without an answer.
    Overflowed,
    /// It gave no answer within [`CaptureSpec::timeout`].
    TimedOut,
    /// The caller cancelled it.
    Cancelled,
}

/// Runs the program of `spec` in a process group of its own, writes `input` to its standard
/// input and keeps that open, and reads its standard output until a line is one `answered` takes.
///
/// Each complete line, without its line break, is given to `answered` once, a line split across
/// reads joined first; only the unfinished line is kept between reads. Every byte read counts
/// against [`CaptureSpec::max_output`]. Its standard error is discarded. On every end but the
/// program's own exit, its process group is killed and the program reaped before this returns;
/// what the program started gets the same signal and is reaped by whatever adopts it. When the
/// returned future is dropped first, the group is killed and the program left to be reaped.
///
/// # Errors
///
/// [`BackendError::Spawn`] when the program cannot be started, and [`BackendError::Io`] when its
/// output cannot be read or it cannot be waited for.
///
/// # Panics
///
/// When called outside a tokio runtime.
pub async fn capture_until(
    spec: &CaptureSpec,
    input: &[u8],
    mut answered: impl FnMut(&[u8]) -> bool,
    cancel: &CancelToken,
) -> Result<Until, BackendError> {
    if cancel.is_cancelled() {
        return Ok(Until::Cancelled);
    }
    let mut command = Command::new(&spec.program);
    command
        .args(&spec.args)
        .env_clear()
        .envs(spec.env.iter().map(|(name, value)| (name, value)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(dir) = &spec.dir {
        command.current_dir(dir);
    }
    let mut child = GroupChild::spawn(&mut command).map_err(|source| BackendError::Spawn {
        program: spec.program.clone(),
        source,
    })?;
    let mut stdin = child.child_mut().stdin.take().expect("the input is piped");
    let mut stdout = child
        .child_mut()
        .stdout
        .take()
        .expect("the output is piped");
    let deadline = Instant::now() + spec.timeout;
    let mut written = 0;
    let mut read = 0;
    let mut line = Vec::new();
    let mut chunk = vec![0; READ_CHUNK];
    let mut output_ended = false;
    let end = loop {
        tokio::select! {
            sent = stdin.write(&input[written..]), if written < input.len() => match sent {
                Ok(count) => written += count,
                // A program that does not read its input may still answer.
                Err(_) => written = input.len(),
            },
            // One byte past the bound at most, which tells an overflow from output that ends there.
            got = stdout.read(&mut chunk[..wanted(read, spec.max_output)]), if !output_ended => {
                let count = match got {
                    Ok(count) => count,
                    Err(error) => break Err(io_error("read the program's output")(error)),
                };
                if count == 0 {
                    output_ended = true;
                    continue;
                }
                let within = count.min(spec.max_output - read);
                read += within;
                if let Some(answer) = take_lines(&mut line, &chunk[..within], &mut answered) {
                    break Ok(Until::Answered(answer));
                }
                if within < count {
                    break Ok(Until::Overflowed);
                }
            }
            waited = child.child_mut().wait(), if output_ended => {
                match waited {
                    Ok(status) => return Ok(Until::Ended { status: ExitStatus::from_std(status) }),
                    Err(error) => break Err(io_error("wait for the program")(error)),
                }
            }
            () = sleep_until(deadline) => break Ok(Until::TimedOut),
            () = cancel.cancelled() => break Ok(Until::Cancelled),
        }
    };
    child
        .kill_and_reap()
        .await
        .map_err(io_error("wait for the program"))?;
    end
}

/// How many bytes of standard output [`capture_until`] reads at once.
const READ_CHUNK: usize = 8 * 1024;

/// How many bytes the next read of standard output asks for, `read` of them read so far: never
/// more than one past `max_output`.
fn wanted(read: usize, max_output: usize) -> usize {
    READ_CHUNK.min(max_output - read + 1)
}

/// Adds `bytes` to the unfinished `line`, giving `answered` each line they complete, and returns
/// the first line it takes.
fn take_lines(
    line: &mut Vec<u8>,
    bytes: &[u8],
    answered: &mut impl FnMut(&[u8]) -> bool,
) -> Option<Vec<u8>> {
    let mut rest = bytes;
    while let Some(end) = rest.iter().position(|byte| *byte == b'\n') {
        line.extend_from_slice(&rest[..end]);
        if answered(line) {
            return Some(mem::take(line));
        }
        line.clear();
        rest = &rest[end + 1..];
    }
    line.extend_from_slice(rest);
    None
}
