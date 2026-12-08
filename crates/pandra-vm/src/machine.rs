//! The machine every platform presents: Virtualization.framework's on macOS, none elsewhere, and
//! the scripted machine of the `failpoints` feature for tests.

use std::fmt;
use std::future::Future;
use std::os::fd::OwnedFd;
use std::pin::Pin;
use std::time::Duration;

use crate::config::{MachineConfig, Share};
use crate::error::{StopOutcome, StopReason, VmError};
use crate::platform::Framework;

/// A machine that was asked to start.
pub struct Machine {
    inner: Inner,
}

enum Inner {
    Framework(Framework),
    #[cfg(feature = "failpoints")]
    Scripted(crate::scripted::ScriptedMachine),
}

/// A machine and the host's end of its network device.
#[derive(Debug)]
pub struct Started {
    /// The machine.
    pub machine: Machine,
    /// The host end of the network device's datagram socket pair, when the machine has one.
    pub network: Option<OwnedFd>,
}

impl Machine {
    /// Builds the machine on its queue and asks the framework to start it, returning before the
    /// framework answers. The future awaits only the queue's build, and the start is posted only
    /// once the build returned to it, so a future dropped before that asks for no start.
    ///
    /// # Errors
    ///
    /// [`VmError::Unsupported`], always where the host has no Virtualization.framework;
    /// [`VmError::EntitlementMissing`], [`VmError::KernelNotAnImage`], and
    /// [`VmError::InvalidConfig`].
    pub async fn start(config: MachineConfig) -> Result<Started, VmError> {
        let (framework, network) = Framework::start(config).await?;
        Ok(Started {
            machine: Self {
                inner: Inner::Framework(framework),
            },
            network,
        })
    }

    /// The framework's answer to the start: `Ok` once the machine runs. Dropping it leaves the
    /// start pending and the machine owned.
    pub fn started(&self) -> impl Future<Output = Result<(), VmError>> + Send + 'static {
        let answer: Pin<Box<dyn Future<Output = _> + Send>> = match &self.inner {
            Inner::Framework(framework) => Box::pin(framework.started()),
            #[cfg(feature = "failpoints")]
            Inner::Scripted(scripted) => Box::pin(scripted.started()),
        };
        answer
    }

    /// A connection to the guest's vsock `port`, tried until `deadline`.
    ///
    /// # Errors
    ///
    /// [`VmError::Stopped`] once the machine stopped, and [`VmError::GuestUnreachable`] at the
    /// deadline.
    pub async fn connect(&self, port: u32, deadline: Duration) -> Result<OwnedFd, VmError> {
        match &self.inner {
            Inner::Framework(framework) => framework.connect(port, deadline).await,
            #[cfg(feature = "failpoints")]
            Inner::Scripted(scripted) => scripted.connect(port, deadline).await,
        }
    }

    /// Replaces the shared directories of the running machine.
    ///
    /// # Errors
    ///
    /// [`VmError::InvalidConfig`] for the shares, and [`VmError::Stopped`].
    pub async fn set_shares(&self, shares: Vec<Share>) -> Result<(), VmError> {
        match &self.inner {
            Inner::Framework(framework) => framework.set_shares(shares).await,
            #[cfg(feature = "failpoints")]
            Inner::Scripted(_) => Ok(()),
        }
    }

    /// Why the machine stopped, once it did.
    pub fn stopped(&self) -> impl Future<Output = StopReason> + Send + 'static {
        let reason: Pin<Box<dyn Future<Output = StopReason> + Send>> = match &self.inner {
            Inner::Framework(framework) => Box::pin(framework.stopped()),
            #[cfg(feature = "failpoints")]
            Inner::Scripted(scripted) => Box::pin(scripted.stopped()),
        };
        reason
    }

    /// The last bytes the guest wrote to its console.
    ///
    /// # Panics
    ///
    /// When the console's lock is poisoned, which nothing that holds it can do.
    #[must_use]
    pub fn console_tail(&self) -> Vec<u8> {
        match &self.inner {
            Inner::Framework(framework) => framework.console_tail(),
            #[cfg(feature = "failpoints")]
            Inner::Scripted(_) => Vec::new(),
        }
    }

    /// Waits up to `grace` for the machine to stop by itself, then stops it by force; says whether
    /// the machine confirmed the stop. It returns within `grace` and the forced stop's own bound,
    /// whatever the queue does.
    pub async fn stop(&self, grace: Duration) -> StopOutcome {
        match &self.inner {
            Inner::Framework(framework) => framework.stop(grace).await,
            #[cfg(feature = "failpoints")]
            Inner::Scripted(scripted) => scripted.stop(grace).await,
        }
    }
}

#[cfg(feature = "failpoints")]
impl Machine {
    /// [`Machine::start`]'s stand-in for tests, which answers as `script` says: ready at once,
    /// except that it never returns for [`ScriptedStart::QueueStalls`](crate::ScriptedStart).
    pub async fn scripted(script: crate::MachineScript) -> Started {
        Started {
            machine: Self {
                inner: Inner::Scripted(crate::scripted::ScriptedMachine::start(script).await),
            },
            network: None,
        }
    }
}

impl fmt::Debug for Machine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Machine").finish_non_exhaustive()
    }
}

const _: () = {
    const fn assert_shared<T: Send + Sync + 'static>() {}
    assert_shared::<Machine>();
};
