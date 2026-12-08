//! Bounded child processes: every program the secret stores run gets a cleared environment, no
//! terminal input, a time limit that kills its whole process group, a cap on its standard output,
//! and a kept tail of its standard error for diagnostics.

use std::ffi::OsString;
use std::fmt;
use std::io;
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use pandra_fs::{CancelToken, GroupChild, read_head};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::Command;

/// How many bytes of a child's standard error are kept: the end, where tools put their message.
pub const STDERR_TAIL: usize = 4096;

/// The most bytes of a child's standard output that are read: a secret, a credential helper's
/// JSON answer, or a version line, each far smaller. A child that writes more is killed.
pub const MAX_STDOUT: u64 = 1024 * 1024;

/// How many bytes one read of standard error takes.
const READ_CHUNK: usize = 8192;

/// A child process to run.
pub struct ChildSpec<'a> {
    /// The program.
    pub program: &'a Path,
    /// Its arguments.
    pub args: &'a [OsString],
    /// The complete environment of the child.
    pub env: Vec<(OsString, OsString)>,
    /// Its working directory, or Pandra's when `None`.
    pub cwd: Option<&'a Path>,
    /// Bytes written to its standard input, which is then closed; `None` connects `/dev/null`.
    pub stdin: Option<Vec<u8>>,
    /// How long it may run before its process group is killed.
    pub timeout: Duration,
}

impl fmt::Debug for ChildSpec<'_> {
    // The environment and standard input may hold secrets.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChildSpec")
            .field("program", &self.program)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

/// How a child ended and what it printed.
pub struct Finished {
    /// The exit code, or `None` when a signal ended it.
    pub status: Option<i32>,
    /// All of its standard output, at most [`MAX_STDOUT`] bytes.
    pub stdout: Vec<u8>,
    /// The last [`STDERR_TAIL`] bytes of its standard error.
    pub stderr: Vec<u8>,
}

impl fmt::Debug for Finished {
    // Standard output may be a secret, such as a credential helper's answer.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Finished")
            .field("status", &self.status)
            .field("stdout_len", &self.stdout.len())
            .finish_non_exhaustive()
    }
}

impl Finished {
    /// Standard error for a diagnostic: the kept tail as text, invalid UTF-8 replaced.
    pub fn stderr_text(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }
}

/// Why a child did not finish.
#[derive(Debug)]
pub enum ChildFailure {
    /// It could not be started.
    Spawn(io::Error),
    /// It did not end within its limit, and its process group was killed.
    Timeout {
        /// The limit.
        limit: Duration,
        /// The last bytes of its standard error.
        stderr_tail: Vec<u8>,
    },
    /// Its input or output failed, or its standard output was larger than [`MAX_STDOUT`], which
    /// is an error of kind [`io::ErrorKind::InvalidData`]; its process group was killed.
    Io(io::Error),
    /// The operation was cancelled, and its process group was killed.
    Cancelled,
}

/// How the timed part of a run ended.
enum Outcome {
    Done(io::Result<(ExitStatus, Vec<u8>)>),
    TimedOut,
    Cancelled,
}

/// Runs a child in a process group of its own, writing its input and reading both of its outputs
/// at once, and waits for it to end.
///
/// At the time limit, on cancellation, when its standard output passes [`MAX_STDOUT`], or when the
/// returned future is dropped first, the child's process group is killed, so a shell's own
/// children go with it.
///
/// # Errors
///
/// [`ChildFailure`]: it could not start, timed out, its input or output failed, or the operation
/// was cancelled.
///
/// # Panics
///
/// Never: both outputs are piped before the child starts.
pub async fn run_child(
    spec: ChildSpec<'_>,
    cancel: &CancelToken,
) -> Result<Finished, ChildFailure> {
    if cancel.is_cancelled() {
        return Err(ChildFailure::Cancelled);
    }
    let mut command = Command::new(spec.program);
    command
        .args(spec.args)
        .env_clear()
        .envs(spec.env)
        .stdin(if spec.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(cwd) = spec.cwd {
        command.current_dir(cwd);
    }
    let mut child = GroupChild::spawn(&mut command).map_err(ChildFailure::Spawn)?;
    let stdin = child.child_mut().stdin.take();
    let mut stdout = child
        .child_mut()
        .stdout
        .take()
        .expect("standard output is piped");
    let mut stderr = child
        .child_mut()
        .stderr
        .take()
        .expect("standard error is piped");
    let input = spec.stdin;
    // Outside the timed future, so a timeout still has the tail.
    let mut tail = Vec::new();

    let run = async {
        let write = async {
            if let (Some(mut pipe), Some(bytes)) = (stdin, input) {
                match pipe.write_all(&bytes).await {
                    // A child that exits without reading its input is judged by its exit.
                    Err(error) if error.kind() != io::ErrorKind::BrokenPipe => return Err(error),
                    _ => {}
                }
                // Dropping the pipe closes it, so the child sees the end of its input.
            }
            Ok(())
        };
        let read = async {
            let (out, more) = read_head(&mut stdout, MAX_STDOUT).await?;
            if more {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "the output is larger than 1 MiB",
                ));
            }
            Ok(out)
        };
        // The first error ends the other two, so a child still writing is killed at once.
        let ((), out, ()) = tokio::try_join!(write, read, read_tail(&mut stderr, &mut tail))?;
        let status = child.child_mut().wait().await?;
        Ok((status, out))
    };
    let outcome = tokio::select! {
        result = tokio::time::timeout(spec.timeout, run) => match result {
            Ok(done) => Outcome::Done(done),
            Err(_) => Outcome::TimedOut,
        },
        () = cancel.cancelled() => Outcome::Cancelled,
    };
    // On a failure the child's group is killed before it is reaped; an error waiting for it
    // leaves nothing to clean up.
    match outcome {
        Outcome::Done(Ok((status, stdout))) => Ok(Finished {
            status: status.code(),
            stdout,
            stderr: tail,
        }),
        Outcome::Done(Err(error)) => {
            let _ = child.kill_and_reap().await;
            Err(ChildFailure::Io(error))
        }
        Outcome::TimedOut => {
            let _ = child.kill_and_reap().await;
            Err(ChildFailure::Timeout {
                limit: spec.timeout,
                stderr_tail: tail,
            })
        }
        Outcome::Cancelled => {
            let _ = child.kill_and_reap().await;
            Err(ChildFailure::Cancelled)
        }
    }
}

/// Reads `reader` to its end, keeping its last [`STDERR_TAIL`] bytes in `tail`.
async fn read_tail(reader: &mut (impl AsyncRead + Unpin), tail: &mut Vec<u8>) -> io::Result<()> {
    let mut buf = [0; READ_CHUNK];
    loop {
        let read = reader.read(&mut buf).await?;
        if read == 0 {
            return Ok(());
        }
        tail.extend_from_slice(&buf[..read]);
        if tail.len() > STDERR_TAIL {
            tail.drain(..tail.len() - STDERR_TAIL);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `script` with `/bin/sh`, with 30 seconds to finish.
    async fn sh(script: &str) -> Result<Finished, ChildFailure> {
        let args = [OsString::from("-c"), OsString::from(script)];
        run_child(
            ChildSpec {
                program: Path::new("/bin/sh"),
                args: &args,
                env: vec![("PATH".into(), "/usr/bin:/bin".into())],
                cwd: None,
                stdin: None,
                timeout: Duration::from_secs(30),
            },
            &CancelToken::new(),
        )
        .await
    }

    #[tokio::test]
    async fn stderr_keeps_the_last_bytes() {
        let finished = sh("printf start >&2; printf '%06000d' 0 >&2; printf end >&2")
            .await
            .unwrap();
        assert_eq!(finished.status, Some(0));
        assert!(finished.stdout.is_empty(), "nothing on standard output");
        assert_eq!(finished.stderr.len(), 4096);
        assert_eq!(finished.stderr_text(), format!("{}end", "0".repeat(4093)));
    }

    #[tokio::test]
    async fn stdout_is_read_up_to_one_mib() {
        let rows = [
            ("at the cap", "head -c 1048576 /dev/zero", Ok(1_048_576)),
            // The child goes on running, so the row fails unless it is killed at the cap.
            (
                "past the cap",
                "head -c 1048577 /dev/zero; exec sleep 60",
                Err(io::ErrorKind::InvalidData),
            ),
        ];
        for (name, script, expected) in rows {
            // Shorter than the child's sleep and the 30-second limit, so a run that waits for the
            // child, inside the limit or in its cleanup after it, fails the row.
            let finished = tokio::time::timeout(Duration::from_secs(20), sh(script))
                .await
                .unwrap_or_else(|_| panic!("{name}: the run waited for the child"));
            let read = match finished {
                Ok(finished) => Ok(finished.stdout.len()),
                Err(ChildFailure::Io(error)) => Err(error.kind()),
                Err(failure) => panic!("{name}: {failure:?}"),
            };
            assert_eq!(read, expected, "{name}");
        }
    }
}
