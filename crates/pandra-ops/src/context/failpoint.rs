//! Points where a test can make the process die, to check what the next command finds.
//!
//! They act only in a build with the `failpoints` feature and only when the context names them,
//! so a release build passes each point without looking.

#[cfg(feature = "failpoints")]
use std::str::FromStr;

#[cfg(feature = "failpoints")]
use pandra_package::Untrusted;

use crate::Context;

/// A point between two durable steps where a test can make the process die.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Failpoint {
    /// A new session's record was written, before its creator returns.
    AfterSessionRecord,
    /// A removal's intent was recorded, before anything is removed.
    AfterRemovalIntent,
    /// A session's workspace was taken away, before its record is deleted.
    AfterWorkspaceRemoved,
    /// An error point, not a crash: the clone of a new session's VM disk fails as on a volume
    /// without clones.
    DiskCloneUnsupported,
    /// An error point, not a crash: a new session's record cannot be written.
    SessionRecordFails,
    /// An error point, not a crash: the run's record fails to take a new session whose own
    /// record was written, as a full disk would make it fail.
    TakeAfterSessionRecord,
    /// An edit of the guild file was written, before the lockfile is.
    AfterGuildFileWritten,
    /// An error point, not a crash: a launch in a VM fails right after the VM started, which the
    /// run holds.
    AfterVmStarted,
    /// An error point, not a crash: the host's interface addresses cannot be read.
    HostAddressesUnreadable,
    /// An error point, not a crash: the flush after the write that makes a new session resumable
    /// fails, the write having succeeded.
    ResumableFlushFails,
}

/// Every failure point, for reading names back.
#[cfg(feature = "failpoints")]
const ALL: [Failpoint; 10] = [
    Failpoint::AfterSessionRecord,
    Failpoint::AfterRemovalIntent,
    Failpoint::AfterWorkspaceRemoved,
    Failpoint::DiskCloneUnsupported,
    Failpoint::SessionRecordFails,
    Failpoint::TakeAfterSessionRecord,
    Failpoint::AfterGuildFileWritten,
    Failpoint::AfterVmStarted,
    Failpoint::HostAddressesUnreadable,
    Failpoint::ResumableFlushFails,
];

#[cfg(feature = "failpoints")]
impl Failpoint {
    /// The point's name in `PANDRA_FAILPOINTS`, such as `after_session_record`.
    pub fn name(self) -> &'static str {
        match self {
            Self::AfterSessionRecord => "after_session_record",
            Self::AfterRemovalIntent => "after_removal_intent",
            Self::AfterWorkspaceRemoved => "after_workspace_removed",
            Self::DiskCloneUnsupported => "disk_clone_unsupported",
            Self::SessionRecordFails => "session_record_fails",
            Self::TakeAfterSessionRecord => "take_after_session_record",
            Self::AfterGuildFileWritten => "after_guild_file_written",
            Self::AfterVmStarted => "after_vm_started",
            Self::HostAddressesUnreadable => "host_addresses_unreadable",
            Self::ResumableFlushFails => "resumable_flush_fails",
        }
    }
}

/// A name in `PANDRA_FAILPOINTS` that names no failure point.
#[cfg(feature = "failpoints")]
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("no failure point is named {}", Untrusted(.0))]
pub struct UnknownFailpoint(pub String);

/// Reads a point's name as [`Failpoint::name`] writes it.
#[cfg(feature = "failpoints")]
impl FromStr for Failpoint {
    type Err = UnknownFailpoint;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        ALL.into_iter()
            .find(|point| point.name() == name)
            .ok_or_else(|| UnknownFailpoint(name.to_owned()))
    }
}

/// Aborts the process at `point` when the context names it, as a crash would end it there.
#[cfg(feature = "failpoints")]
pub(crate) fn hit(cx: &Context, point: Failpoint) {
    if cx.failpoints().contains(&point) {
        std::process::abort();
    }
}

/// Passes `point`: only a build with the `failpoints` feature acts on it.
#[cfg(not(feature = "failpoints"))]
pub(crate) fn hit(_cx: &Context, _point: Failpoint) {}

/// Whether the error point `point` fails the step it stands for, which the context names; never
/// without the `failpoints` feature.
#[cfg(feature = "failpoints")]
pub(crate) fn fails(cx: &Context, point: Failpoint) -> bool {
    cx.failpoints().contains(&point)
}

/// Whether the error point `point` fails its step: never without the `failpoints` feature.
#[cfg(not(feature = "failpoints"))]
pub(crate) fn fails(_cx: &Context, _point: Failpoint) -> bool {
    false
}

/// The `io_error` of the error point `point` when it fails its step, as [`fails`] says.
///
/// # Errors
///
/// `io_error` naming the point.
pub(crate) fn error_at(cx: &Context, point: Failpoint) -> Result<(), crate::OpError> {
    if fails(cx, point) {
        return Err(crate::OpError::new(
            pandra_protocol::ErrorCode::IoError,
            format!("{point:?} failed"),
        ));
    }
    Ok(())
}
