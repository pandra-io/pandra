//! Generated and external workspaces.
//!
//! A generated workspace is made for a session under `<data>/workspaces/` and never reused. One
//! that is removed is first renamed into `tmp/` under the store-wide lock, so it is gone at once,
//! and deleted after the lock is released; harness homes and agent environments are removed the
//! same way (`take_out`). An external workspace is a directory the user names; it is only
//! validated here.

use std::fs::{self, DirBuilder, Permissions};
use std::io;
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use super::WorkspaceOwner;
use pandra_fs::{FsError, StoreLock, remove_tree};
use thiserror::Error;

use super::{SessionError, Sessions, from_store, io_error};
use crate::layout::DIR_MODE;
use crate::store::claim_temporary;
use crate::{StoreError, io_error as store_io};

/// The prefix of the directory a removed workspace waits in to be deleted.
const REMOVE_PREFIX: &str = "workspace-remove";

/// The owner write bit. Linux moves a directory to another parent only when the directory itself
/// is writable, since its `..` entry changes.
const OWNER_WRITE: u32 = 0o200;

/// An external workspace is unusable.
#[derive(Debug, Error)]
pub enum WorkspaceError {
    /// There is nothing at the path.
    #[error("the workspace directory does not exist")]
    NotFound {
        /// The directory as given.
        dir: PathBuf,
    },
    /// It is not a directory.
    #[error("the workspace is not a directory")]
    NotDirectory {
        /// The directory as given.
        dir: PathBuf,
    },
    /// It is inside Pandra's data directory, where agents must not work.
    #[error("the workspace is inside the data directory")]
    InsideDataDir {
        /// The directory's canonical path.
        dir: PathBuf,
    },
    /// Its canonical path is not valid UTF-8, so a record cannot hold it.
    #[error("the workspace path is not valid UTF-8")]
    NotUtf8 {
        /// The directory as given.
        dir: PathBuf,
    },
    /// Resolving the path failed.
    #[error("cannot use the workspace directory")]
    Io {
        /// The path the operation was on.
        path: PathBuf,
        /// The operating system's error.
        #[source]
        source: io::Error,
    },
}

/// Checks the external workspace `dir` and returns its canonical path, which is what a session
/// records.
///
/// # Errors
///
/// [`WorkspaceError`] when `dir` is missing, is not a directory, is inside `data_dir`, or has a
/// path that is not UTF-8.
pub fn external_workspace(dir: &Path, data_dir: &Path) -> Result<PathBuf, WorkspaceError> {
    let io = |path: &Path| {
        let path = path.to_path_buf();
        move |source| WorkspaceError::Io { path, source }
    };
    let canonical = match fs::canonicalize(dir) {
        Ok(canonical) => canonical,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(WorkspaceError::NotFound {
                dir: dir.to_path_buf(),
            });
        }
        Err(error) => return Err(io(dir)(error)),
    };
    if !fs::metadata(&canonical).map_err(io(dir))?.is_dir() {
        return Err(WorkspaceError::NotDirectory {
            dir: dir.to_path_buf(),
        });
    }
    // A data directory that does not exist yet, as before a machine's first run, holds nothing.
    let data = match fs::canonicalize(data_dir) {
        Ok(data) => Some(data),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(io(data_dir)(error)),
    };
    if data.is_some_and(|data| canonical.starts_with(data)) {
        return Err(WorkspaceError::InsideDataDir { dir: canonical });
    }
    if canonical.to_str().is_none() {
        return Err(WorkspaceError::NotUtf8 {
            dir: dir.to_path_buf(),
        });
    }
    Ok(canonical)
}

/// Whether the directory `path` holds any entry, hidden ones included.
///
/// # Errors
///
/// [`FsError::Io`] when it cannot be read.
pub fn has_content(path: &Path) -> Result<bool, FsError> {
    let io = |operation| {
        let path = path.to_path_buf();
        move |source| FsError::Io {
            operation,
            path,
            source,
        }
    };
    let mut entries = fs::read_dir(path).map_err(io("read the directory"))?;
    entries
        .next()
        .transpose()
        .map(|entry| entry.is_some())
        .map_err(io("read the directory"))
}

/// A directory renamed out of its place, waiting to be deleted: a workspace, a harness home, a
/// agent environment, or one of its generations.
#[derive(Debug)]
#[must_use = "the files stay in tmp/ until finish is called"]
pub struct PendingDelete {
    dir: PathBuf,
}

impl PendingDelete {
    /// Where the files wait to be deleted.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Deletes the files. Call it after releasing the store-wide lock.
    ///
    /// # Errors
    ///
    /// [`FsError::Io`] when something cannot be deleted; what is left in `tmp/` is harmless.
    pub fn finish(self) -> Result<(), FsError> {
        remove_tree(&self.dir)
    }
}

/// Renames the directory at `path` into a new directory claimed in `tmp` with a name starting
/// with `prefix`, so it is gone from its place at once, and returns what deletes it; `None` when
/// nothing is there.
///
/// Only a directory moves: the rename onto the claimed directory refuses a link or a file at
/// `path` (`EISDIR`), which is then an error and stays where it is, with what a link points at,
/// never followed. A directory gets the owner write bit first, which a move to another parent
/// needs, and gets its mode back, best effort, when it cannot be moved.
pub(crate) fn take_out(
    path: &Path,
    tmp: &Path,
    prefix: &str,
) -> Result<Option<PendingDelete>, StoreError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(store_io(path)(error)),
    };
    if metadata.is_dir() {
        let mode = metadata.permissions().mode() | OWNER_WRITE;
        fs::set_permissions(path, Permissions::from_mode(mode)).map_err(store_io(path))?;
    }
    let moved = claim_temporary(tmp, prefix).and_then(|removed| {
        // The rename replaces the empty directory just claimed, so it cannot land on anything
        // another process uses.
        match fs::rename(path, &removed) {
            Ok(()) => Ok(removed),
            Err(error) => {
                // Best effort: the rename's error is the one to report.
                let _ = fs::remove_dir(&removed);
                Err(store_io(path)(error))
            }
        }
    });
    if moved.is_err() && metadata.is_dir() {
        // Best effort: a directory that stays in its place keeps the mode it had.
        let _ = fs::set_permissions(path, metadata.permissions());
    }
    Ok(Some(PendingDelete { dir: moved? }))
}

impl Sessions {
    /// Creates the generated workspace of `owner`, a session or a quest, empty and with mode
    /// 0700, and returns its path.
    ///
    /// # Errors
    ///
    /// [`SessionError::Io`] when it cannot be created, including when the directory exists: a
    /// generated workspace is never reused.
    pub fn create_generated(&self, owner: &WorkspaceOwner) -> Result<PathBuf, SessionError> {
        let path = self.layout.generated_workspace(owner);
        DirBuilder::new()
            .mode(DIR_MODE)
            .create(&path)
            .map_err(io_error(&path))?;
        Ok(path)
    }

    /// Renames the generated workspace of `owner` into `tmp/`, so it is gone at once, and
    /// returns what deletes it; `None` when it is already gone.
    ///
    /// The path is recomputed from the owner's ID, never taken from a record. A link or a file in
    /// its place is refused and stays, with what a link points at, never followed.
    ///
    /// # Errors
    ///
    /// [`SessionError::Io`] when the directory cannot be moved, a link or a file in its place
    /// included.
    pub fn take_workspace(
        &self,
        _lock: &StoreLock<'_>,
        owner: &WorkspaceOwner,
    ) -> Result<Option<PendingDelete>, SessionError> {
        take_out(
            &self.layout.generated_workspace(owner),
            &self.layout.tmp(),
            REMOVE_PREFIX,
        )
        .map_err(from_store)
    }
}
