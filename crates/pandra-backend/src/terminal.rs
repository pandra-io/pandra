//! A harness that takes over the terminal: started on Pandra's standard streams and in Pandra's
//! process group, which holds the terminal's foreground, so it reads the keys and job control
//! works; stopped by signalling it alone; and the terminal's modes put back when a signal ended
//! it, since a program killed in raw mode cannot restore them itself, or when Pandra stopped it,
//! since one that caught the signal may not have.

use std::io;

use rustix::termios::{OptionalActions, Termios, tcgetattr, tcsetattr};

use crate::launch::{BackendError, ExitInfo, ExitStatus, HarnessProcess, ProcessSpec, StopSignal};

/// A harness running on the terminal, which Pandra forwards stops to and waits for.
#[derive(Debug)]
pub struct TerminalSession {
    process: HarnessProcess,
    /// The modes of the terminal on standard input before the launch; `None` when standard input
    /// is not a terminal.
    saved: Option<Termios>,
}

impl TerminalSession {
    /// Saves the modes of the terminal on standard input, when it is one, and starts `spec`, made
    /// with [`StdioMode::Terminal`](pandra_harness::StdioMode::Terminal), on the terminal.
    ///
    /// # Errors
    ///
    /// The errors of [`launch`](crate::launch).
    ///
    /// # Panics
    ///
    /// When called outside a tokio runtime.
    pub fn start(spec: &ProcessSpec) -> Result<TerminalSession, BackendError> {
        spec.write_files()?;
        Self::spawn(spec)
    }

    /// Starts `spec` on the terminal as [`start`](Self::start) does, without writing any file:
    /// for the client of an attached launch, whose server's spec holds the launch's files.
    pub(crate) fn spawn(spec: &ProcessSpec) -> Result<TerminalSession, BackendError> {
        let saved = tcgetattr(io::stdin()).ok();
        let process = crate::launch::spawn(spec)?;
        Ok(TerminalSession { process, saved })
    }

    /// The harness's process ID.
    pub fn pid(&self) -> u32 {
        self.process.pid()
    }

    /// The harness's start time, as [`HarnessProcess::started_at`] gives it.
    pub fn started_at(&self) -> &str {
        self.process.started_at()
    }

    /// Sends `signal` to the harness alone: the rest of its process group is Pandra and the jobs
    /// of the user's shell.
    pub fn forward(&mut self, signal: StopSignal) {
        self.process.signal(signal);
    }

    /// Waits for the harness's exit and reaps it, then puts the saved modes back on the terminal
    /// when a signal ended it, Pandra stopped it, or the guest's ssh failed.
    ///
    /// Dropping the future and waiting again loses nothing.
    ///
    /// # Errors
    ///
    /// [`BackendError::Io`] when the harness cannot be waited for, and [`BackendError::Ssh`] when
    /// the guest's ssh failed.
    pub async fn wait(&mut self) -> Result<ExitInfo, BackendError> {
        let waited = self.process.wait().await;
        let restore = match &waited {
            Ok(exit) => matches!(exit.status, ExitStatus::Signal(_)) || exit.signalled_by_pandra,
            Err(error) => matches!(error, BackendError::Ssh { .. }),
        };
        if let (true, Some(saved)) = (restore, &self.saved) {
            // Best effort: a terminal that is gone has no modes to restore.
            let _ = tcsetattr(io::stdin(), OptionalActions::Now, saved);
        }
        waited
    }
}
