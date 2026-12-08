//! What a run holds of its VM: the machine it started, the facts its record keeps, and the lock
//! of the disk, which outlives a stop the machine did not confirm.

use std::sync::{Arc, Mutex};

use pandra_protocol::{RunVm, SessionId};
use pandra_state::HomeLock;

use super::Run;
use crate::OpError;
use crate::run::vm::start::VmRun;

/// The home locks that guard the disks of machines whose stop was not confirmed, which a machine
/// may still write: kept until the process exits, at most one per run of the process.
static KEPT_HOME_LOCKS: Mutex<Vec<HomeLock>> = Mutex::new(Vec::new());

impl Run {
    /// Records the run's VM in its record, once, before its harness starts.
    ///
    /// # Errors
    ///
    /// `io_error` when the record cannot be written.
    pub(crate) fn set_vm(&mut self, vm: Option<RunVm>) -> Result<(), OpError> {
        self.write_run(|run| run.vm = vm.map(Box::new))
    }

    /// Holds `vm` as the run's, from the moment its machine was asked to start, so the entry
    /// point stops it whatever comes after.
    pub(crate) fn hold_vm(&mut self, vm: Arc<VmRun>) {
        self.vm = Some(vm);
    }

    /// The run's VM, while it holds one.
    pub(crate) fn vm(&self) -> Option<&Arc<VmRun>> {
        self.vm.as_ref()
    }

    /// Takes the run's VM to stop it.
    pub(crate) fn take_vm(&mut self) -> Option<Arc<VmRun>> {
        self.vm.take()
    }

    /// Keeps the run's lock of `home` until the process exits, so neither a resume nor a removal
    /// takes the disk it guards while a machine may still write it; the run's end releases every
    /// other lock as before.
    pub(crate) fn keep_home_lock(&mut self, home: &SessionId) {
        if let Some(at) = self.homes.iter().position(|lock| lock.id() == home) {
            let lock = self.homes.remove(at);
            KEPT_HOME_LOCKS
                .lock()
                .expect("the kept locks are never poisoned")
                .push(lock);
        }
    }
}
