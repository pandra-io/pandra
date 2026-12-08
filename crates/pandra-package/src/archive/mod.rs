//! The canonical archive of a package directory (specification section 8).

mod header;
pub(crate) mod read;
mod write;

pub(crate) use read::{ArchiveError, Limits, read};
pub(crate) use write::write;

/// The most bytes of a link target retained for diagnostics, as `PATH_MAX`.
pub const MAX_LINK_TARGET_BYTES: u64 = 4096;
