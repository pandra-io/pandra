//! A machine without the framework, whose start and forced stop answer as a script says, so tests
//! on any platform reach what a Mac's framework does when its queue never builds a machine, a
//! start never answers, or a forced stop fails.

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Mutex, watch};

use crate::error::{StopOutcome, StopReason, VmError};
use crate::stop::{ForcedStop, FrameworkState, stop_outcome};

/// How a scripted machine answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineScript {
    /// How its start answers.
    pub start: ScriptedStart,
    /// How the framework answers its forced stop.
    pub stop: ScriptedStop,
    /// A file whose appearance stops the machine by itself, as a guest that powered off or died:
    /// the stop is recorded as the guest's, which a test creates to stop it under a run.
    pub dies_when: Option<PathBuf>,
}

/// How a scripted machine's start answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptedStart {
    /// The machine runs at once.
    Running,
    /// `started()` never answers, and the machine stays starting, when the framework cannot stop
    /// it.
    Pending,
    /// [`Machine::scripted`](crate::Machine::scripted) never returns, as a start whose queue never
    /// builds the machine.
    QueueStalls,
}

/// How the framework answers a scripted machine's forced stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptedStop {
    /// It stops.
    Stopped,
    /// Its completion handler answers with an error, and the machine keeps running.
    Failed,
}

/// What a scripted machine is now.
#[derive(Debug, Clone)]
struct Status {
    framework: FrameworkState,
    /// The first reason recorded for a stop.
    stopped: Option<StopReason>,
}

/// Records the guest's stop of the machine whose status `status` is once `marker` exists, polling
/// until then or until the machine is dropped.
async fn die_when(marker: PathBuf, status: std::sync::Weak<watch::Sender<Status>>) {
    loop {
        let Some(status) = status.upgrade() else {
            return;
        };
        if marker.exists() {
            status.send_modify(|status| {
                status.framework = FrameworkState::Stopped;
                status.stopped.get_or_insert(StopReason::GuestStopped);
            });
            return;
        }
        drop(status);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The scripted machine behind a [`Machine`](crate::Machine).
#[derive(Debug)]
pub(crate) struct ScriptedMachine {
    stop_answer: ScriptedStop,
    status: Arc<watch::Sender<Status>>,
    /// Serializes stops, as the framework's machine does.
    stopping: Mutex<()>,
}

impl ScriptedMachine {
    /// A machine as `script` starts it; never returns for [`ScriptedStart::QueueStalls`].
    pub(crate) async fn start(script: MachineScript) -> Self {
        let framework = match script.start {
            ScriptedStart::Running => FrameworkState::Running,
            ScriptedStart::Pending => FrameworkState::Starting,
            ScriptedStart::QueueStalls => std::future::pending().await,
        };
        let status = Arc::new(watch::Sender::new(Status {
            framework,
            stopped: None,
        }));
        if let Some(marker) = script.dies_when {
            tokio::spawn(die_when(marker, Arc::downgrade(&status)));
        }
        Self {
            stop_answer: script.stop,
            status,
            stopping: Mutex::new(()),
        }
    }

    /// The start's answer: `Ok` once the machine left starting.
    pub(crate) fn started(&self) -> impl Future<Output = Result<(), VmError>> + Send + 'static {
        let mut status = self.status.subscribe();
        async move {
            match status
                .wait_for(|status| status.framework != FrameworkState::Starting)
                .await
            {
                Ok(_) => Ok(()),
                Err(_) => Err(VmError::StartFailed {
                    message: "the machine is gone".to_owned(),
                }),
            }
        }
    }

    /// The first stop's reason, once one is recorded.
    pub(crate) fn stopped(&self) -> impl Future<Output = StopReason> + Send + 'static {
        let mut status = self.status.subscribe();
        async move {
            match status.wait_for(|status| status.stopped.is_some()).await {
                Ok(status) => status.stopped.clone().unwrap_or(StopReason::Requested),
                // A dropped machine was stopped by its owner.
                Err(_) => StopReason::Requested,
            }
        }
    }

    /// No guest listens: waits out `deadline` unless the machine stops first.
    pub(crate) async fn connect(
        &self,
        port: u32,
        deadline: Duration,
    ) -> Result<std::os::fd::OwnedFd, VmError> {
        tokio::select! {
            reason = self.stopped() => Err(VmError::Stopped { reason }),
            () = tokio::time::sleep(deadline) => Err(VmError::GuestUnreachable { port, waited: deadline }),
        }
    }

    /// Waits up to `grace` for a stop, then stops the machine as the script answers.
    pub(crate) async fn stop(&self, grace: Duration) -> StopOutcome {
        let _serial = self.stopping.lock().await;
        if self.status.borrow().stopped.is_some() {
            return StopOutcome::Stopped;
        }
        // The script's machine never stops by itself, so this waits out the grace.
        let _ = tokio::time::timeout(grace, self.stopped()).await;
        let current = self.status.borrow().clone();
        // The framework's `canStop` is true only while the machine runs.
        let forced = match (current.framework, self.stop_answer) {
            (FrameworkState::Running, ScriptedStop::Stopped) => ForcedStop::Answered(None),
            (FrameworkState::Running, ScriptedStop::Failed) => {
                ForcedStop::Answered(Some("the scripted forced stop failed".to_owned()))
            }
            _ => ForcedStop::NotAsked,
        };
        let outcome = stop_outcome(current.stopped.as_ref(), &forced, current.framework);
        if outcome == StopOutcome::Stopped {
            self.status.send_modify(|status| {
                status.framework = FrameworkState::Stopped;
                status.stopped.get_or_insert(StopReason::Requested);
            });
        }
        outcome
    }
}
