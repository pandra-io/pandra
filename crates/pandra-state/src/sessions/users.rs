//! Sessions as the users of stored packages: a scan of every session record decides whether a
//! package may be deleted.
//!
//! An agent can write the records, so the scan fails closed: a record that cannot be read could
//! name any package, and while one exists no package that has lost its identities is deleted.

use std::io;
use std::path::PathBuf;

use pandra_fs::{Dirs, StoreLock};
use pandra_package::Digest;

use super::{Listed, SessionError, Sessions};
use crate::StoreError;
use crate::layout::Layout;
use crate::users::{PackageUser, PackageUsers, UnusableRecord};

/// The sessions whose records name a package, in every state, `removing` included.
///
/// Records are read on each scan, and whether a session's owner still runs does not change which
/// package it names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionPackageUsers {
    data_dir: PathBuf,
}

impl SessionPackageUsers {
    /// The users recorded in the data directory of `dirs`, which is read only when a package is
    /// released, so nothing needs to exist yet.
    pub fn new(dirs: &Dirs) -> Self {
        Self {
            data_dir: dirs.data_dir().to_path_buf(),
        }
    }
}

impl PackageUsers for SessionPackageUsers {
    fn users_of(
        &self,
        _lock: &StoreLock<'_>,
        digest: &Digest,
    ) -> Result<Vec<PackageUser>, StoreError> {
        let layout = Layout::new(&self.data_dir);
        let sessions_dir = layout.sessions();
        let listed = Sessions::at(layout)
            .and_then(|sessions| sessions.list())
            .map_err(|error| scan_error(error, sessions_dir))?;
        let mut users = Vec::new();
        for entry in listed {
            match entry {
                Listed::Record(record) if record.agent.package_digest == *digest => {
                    users.push(PackageUser {
                        session_id: record.id.to_string(),
                    });
                }
                Listed::Record(_) => {}
                Listed::Invalid { id, path, problem } => {
                    return Err(StoreError::SessionsUnreadable(UnusableRecord {
                        path,
                        removable: problem.is_removable().then_some(id),
                    }));
                }
            }
        }
        Ok(users)
    }
}

/// The store error for a scan of the records in `sessions_dir` that failed with `error`.
fn scan_error(error: SessionError, sessions_dir: PathBuf) -> StoreError {
    match error {
        SessionError::Io { path, source } => StoreError::Io { path, source },
        // Not a record of a session, so no session removal clears it.
        SessionError::Invalid { path, .. } => StoreError::SessionsUnreadable(UnusableRecord {
            path,
            removable: None,
        }),
        SessionError::Store(error) => error,
        // Listing writes nothing, so it fails in no other way; a failure that did still fails the
        // scan, which keeps every package.
        error => StoreError::Io {
            path: sessions_dir,
            source: io::Error::other(error),
        },
    }
}
