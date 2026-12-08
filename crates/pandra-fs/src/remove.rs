//! Removing a directory tree that may hold read-only directories.

use std::fs::{self, Permissions};
use std::io::{self, ErrorKind};
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use crate::write::{FsError, io_error};

/// The owner write bit.
const OWNER_WRITE: u32 = 0o200;

/// Removes the tree at `path` without following links: a link is removed, never its target.
///
/// The standard removal cannot empty a read-only directory, so when it fails with a permission
/// error the tree is walked once to give every real directory owner write permission, and the
/// removal is tried once more.
///
/// # Errors
///
/// [`FsError::Io`] when the tree cannot be removed.
pub fn remove_tree(path: &Path) -> Result<(), FsError> {
    match fs::remove_dir_all(path) {
        Err(error) if error.kind() == ErrorKind::PermissionDenied => {
            make_writable(path).map_err(io_error("make the tree writable", path))?;
            fs::remove_dir_all(path)
        }
        result => result,
    }
    .map_err(io_error("remove the tree", path))
}

/// Adds owner write permission to every directory under `path`, links excluded.
///
/// A directory without owner read and search permission is made readable too, or its children
/// could not be listed.
fn make_writable(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() {
        return Ok(());
    }
    let mode = metadata.permissions().mode();
    fs::set_permissions(path, Permissions::from_mode(mode | OWNER_WRITE | 0o500))?;
    for entry in fs::read_dir(path)? {
        make_writable(&entry?.path())?;
    }
    Ok(())
}
