//! What can go wrong with a machine, and how a stop ended.

use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

/// An error of the machine or of its configuration.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum VmError {
    /// This host cannot run a machine.
    #[error("this host cannot run a virtual machine: {reason}")]
    Unsupported {
        /// Why.
        reason: UnsupportedReason,
    },
    /// The running binary is not signed with the virtualization entitlement.
    #[error("{} is not signed with the com.apple.security.virtualization entitlement", binary.display())]
    EntitlementMissing {
        /// The running binary.
        binary: PathBuf,
    },
    /// A part of the configuration the framework would refuse.
    #[error("the machine's {part} is invalid: {message}")]
    InvalidConfig {
        /// The part.
        part: ConfigPart,
        /// What is wrong with it.
        message: String,
    },
    /// The kernel is not an uncompressed arm64 `Image`.
    #[error("{} is not an uncompressed arm64 Linux kernel Image", path.display())]
    KernelNotAnImage {
        /// The kernel's file.
        path: PathBuf,
    },
    /// The framework did not start the machine.
    #[error("the machine did not start: {message}")]
    StartFailed {
        /// The framework's error, as `<description> (<domain> <code>)`.
        message: String,
    },
    /// The machine stopped.
    #[error("the machine stopped: {reason}")]
    Stopped {
        /// Why it stopped.
        reason: StopReason,
    },
    /// The guest did not accept a connection to `port` in time.
    #[error("the guest did not accept a connection on vsock port {port} within {} ms", waited.as_millis())]
    GuestUnreachable {
        /// The vsock port.
        port: u32,
        /// How long the connection was tried.
        waited: Duration,
    },
}

/// Why a host cannot run a machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum UnsupportedReason {
    /// The host is not macOS.
    NotMacOs,
    /// The Mac does not have Apple Silicon.
    NotAppleSilicon,
    /// macOS is older than 13.
    OsTooOld,
    /// The framework says this Mac cannot run a machine, such as inside a VM without nested
    /// virtualization.
    VirtualizationUnavailable,
}

impl UnsupportedReason {
    /// The reason as the `details.reason` of `backend_unsupported` names it.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotMacOs => "not_mac_os",
            Self::NotAppleSilicon => "not_apple_silicon",
            Self::OsTooOld => "os_too_old",
            Self::VirtualizationUnavailable => "virtualization_unavailable",
        }
    }
}

impl fmt::Display for UnsupportedReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A part of a machine's configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ConfigPart {
    /// The kernel and its boot loader.
    Kernel,
    /// The root disk.
    Disk,
    /// The shared directories.
    Share,
    /// The network device.
    Network,
    /// The console.
    Console,
    /// The machine as a whole.
    Machine,
}

impl fmt::Display for ConfigPart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Kernel => "kernel",
            Self::Disk => "disk",
            Self::Share => "shared directories",
            Self::Network => "network device",
            Self::Console => "console",
            Self::Machine => "configuration",
        })
    }
}

/// Why a machine stopped: the first reason recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum StopReason {
    /// The guest powered off.
    GuestStopped,
    /// The machine stopped with an error.
    Failed {
        /// The framework's error.
        message: String,
    },
    /// Pandra stopped it.
    Requested,
}

impl fmt::Display for StopReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::GuestStopped => f.write_str("the guest powered off"),
            Self::Failed { message } => write!(f, "it failed: {message}"),
            Self::Requested => f.write_str("it was stopped"),
        }
    }
}

/// How a stop ended.
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopOutcome {
    /// The machine confirmed that it stopped.
    Stopped,
    /// Nothing confirmed the stop, so the machine may still run and write its disk.
    Unconfirmed,
}

const _: () = {
    const fn assert_shared<T: Send + Sync + 'static>() {}
    assert_shared::<VmError>();
    assert_shared::<StopReason>();
};
