//! The machine's backend where Virtualization.framework is not built in: every call says the host
//! cannot run a machine, and no machine of it is ever made.

use std::future::{Future, Ready};
use std::os::fd::OwnedFd;
use std::time::Duration;

use crate::config::{HostLimits, MachineConfig, Share};
use crate::error::{StopOutcome, StopReason, UnsupportedReason, VmError};

/// Why this build cannot run a machine.
const REASON: UnsupportedReason = if cfg!(target_os = "macos") {
    UnsupportedReason::VirtualizationUnavailable
} else {
    UnsupportedReason::NotMacOs
};

fn unsupported() -> VmError {
    VmError::Unsupported { reason: REASON }
}

/// Whether this host and this binary can run a machine.
///
/// # Errors
///
/// [`VmError::Unsupported`], always in this build.
pub fn check_supported() -> Result<(), VmError> {
    Err(unsupported())
}

/// The CPUs and memory a machine may have on this host.
///
/// # Errors
///
/// [`VmError::Unsupported`], always in this build.
pub fn host_limits() -> Result<HostLimits, VmError> {
    Err(unsupported())
}

/// No machine is made without the framework.
pub(crate) enum Framework {}

impl Framework {
    pub(crate) fn start(
        config: MachineConfig,
    ) -> impl Future<Output = Result<(Self, Option<OwnedFd>), VmError>> + Send {
        drop(config);
        std::future::ready(Err(unsupported()))
    }

    pub(crate) fn started(&self) -> Ready<Result<(), VmError>> {
        match *self {}
    }

    pub(crate) fn stopped(&self) -> Ready<StopReason> {
        match *self {}
    }

    pub(crate) fn console_tail(&self) -> Vec<u8> {
        match *self {}
    }

    pub(crate) fn connect(
        &self,
        _port: u32,
        _deadline: Duration,
    ) -> Ready<Result<OwnedFd, VmError>> {
        match *self {}
    }

    pub(crate) fn set_shares(&self, _shares: Vec<Share>) -> Ready<Result<(), VmError>> {
        match *self {}
    }

    pub(crate) fn stop(&self, _grace: Duration) -> Ready<StopOutcome> {
        match *self {}
    }
}
