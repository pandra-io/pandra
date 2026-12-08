//! A child process started in a process group of its own, killed with its group when dropped, and
//! a bounded read of what it prints.

use std::io;
use std::process::ExitStatus;

use rustix::process::{Pid, Signal, kill_process_group};
use tokio::io::{AsyncRead, AsyncReadExt as _};
use tokio::process::{Child, Command};

/// A child that leads its own process group, killed with every process of the group when it is
/// dropped before it was reaped, as when the caller stops waiting for it.
#[derive(Debug)]
pub struct GroupChild(Child);

impl GroupChild {
    /// Starts `command` as the leader of a new process group, so its ID is its group's.
    ///
    /// # Errors
    ///
    /// The error of starting the program.
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        command.process_group(0).spawn().map(Self)
    }

    /// The child, to take its pipes or wait for it.
    pub fn child_mut(&mut self) -> &mut Child {
        &mut self.0
    }

    /// Kills the child and every process in its group, unless it is reaped already: until then
    /// its group ID cannot have been reused.
    pub fn kill_group(&self) {
        if let Some(group) = self
            .0
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .and_then(Pid::from_raw)
        {
            // A group that is gone already is no error.
            let _ = kill_process_group(group, Signal::KILL);
        }
    }

    /// Kills the child's process group, then reaps the child: in that order, since a reaped
    /// child's group ID can be reused.
    ///
    /// # Errors
    ///
    /// The error of waiting for the child.
    pub async fn kill_and_reap(&mut self) -> io::Result<ExitStatus> {
        self.kill_group();
        self.0.wait().await
    }
}

/// The child itself is reaped in the background once dropped.
impl Drop for GroupChild {
    fn drop(&mut self) {
        self.kill_group();
    }
}

/// The first `max` bytes of `reader`, and whether it had more.
///
/// It reads at most `max + 1` bytes, so a reader that never ends is read no further than the byte
/// that shows it had more.
///
/// # Errors
///
/// The error of reading `reader`.
pub async fn read_head(
    reader: &mut (impl AsyncRead + Unpin),
    max: u64,
) -> io::Result<(Vec<u8>, bool)> {
    let mut head = Vec::new();
    (&mut *reader)
        .take(max.saturating_add(1))
        .read_to_end(&mut head)
        .await?;
    let more = u64::try_from(head.len()).map_or(true, |len| len > max);
    if more {
        head.truncate(usize::try_from(max).unwrap_or(usize::MAX));
    }
    Ok((head, more))
}
