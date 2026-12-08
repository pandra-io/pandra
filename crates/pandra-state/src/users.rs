//! Who uses a stored package besides its identities: the sessions whose records name its digest.
//! A package that has lost its last identity stays in the store while sessions use it.

use std::path::PathBuf;

use pandra_fs::StoreLock;
use pandra_package::Digest;
use pandra_protocol::SessionId;

use crate::StoreError;

/// Reports the sessions that use a package, so that releasing it never deletes what a session
/// still needs.
pub trait PackageUsers {
    /// The sessions whose records name `digest`, read under the store-wide lock so that no
    /// session is recorded or removed meanwhile.
    ///
    /// # Errors
    ///
    /// [`StoreError::SessionsUnreadable`] when a session record cannot be read, so that whether
    /// the package is used is unknown, and [`StoreError::Io`] when the records cannot be listed.
    fn users_of(
        &self,
        lock: &StoreLock<'_>,
        digest: &Digest,
    ) -> Result<Vec<PackageUser>, StoreError>;
}

/// A session that uses a package.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PackageUser {
    /// The session's ID.
    pub session_id: String,
}

/// A session record that cannot be used: it could name any package, so while it exists no
/// package that lost its identities is deleted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnusableRecord {
    /// The record's file.
    pub path: PathBuf,
    /// The session whose record it is, when a forced removal of the session removes the record
    /// ([`RecordProblem::is_removable`](crate::RecordProblem::is_removable)); none for one that a
    /// newer Pandra wrote, or a file in `sessions/` that is no session's.
    pub removable: Option<SessionId>,
}

/// Users for a store without sessions, as in tests of the store alone: nothing uses a package.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NoPackageUsers;

impl PackageUsers for NoPackageUsers {
    fn users_of(
        &self,
        _lock: &StoreLock<'_>,
        _digest: &Digest,
    ) -> Result<Vec<PackageUser>, StoreError> {
        Ok(Vec::new())
    }
}
