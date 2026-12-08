//! The state of a session as a reader shows it, and where control sockets may be.
//!
//! A record in `creating` or `active` cannot say whether its owner still lives; the session lock
//! can. Readers derive the state from it and write nothing.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use pandra_protocol::SessionState;

use super::{LockAttempt, SessionError, SessionRecord, Sessions, home_dir, io_error};
use crate::layout::Layout;

/// The directory that holds each user's fallback socket directory, `pandra-<uid>`, used when the
/// data directory's path makes a socket path too long.
pub const SOCKET_FALLBACK_ROOT: &str = "/tmp";

/// How many hex digits name a control socket, which owners choose at random.
const SOCKET_NAME_DIGITS: usize = 12;

/// The only permissions the fallback socket directory may have: the owner's.
const FALLBACK_DIR_MODE: u32 = 0o700;

impl Sessions {
    /// The state of the session of `record` as a reader shows it, derived and never written.
    ///
    /// A record in `creating` or `active` cannot say whether its owner still lives; the session
    /// lock can, because an owner holds the locks of all its sessions until it exits. When the
    /// lock is free the owner is gone, and the session reads as `idle` when it has a conversation
    /// to resume and `unavailable` otherwise. The record stays as it is: the next run that takes
    /// the session rewrites it. A state decided from the record read under the lock, so one that
    /// changed since `record` was read is the one returned.
    ///
    /// # Errors
    ///
    /// [`SessionError::Invalid`] when the record read under the lock cannot be used, and
    /// [`SessionError::Io`] when the lock or the record cannot be read.
    pub fn effective_state(&self, record: &SessionRecord) -> Result<SessionState, SessionError> {
        if !is_owned(record.state) {
            return Ok(record.state);
        }
        let _free = match self.try_lock_session(&record.id) {
            Ok(LockAttempt::Acquired(lock)) => lock,
            Ok(LockAttempt::Busy | LockAttempt::Gone) => return Ok(record.state),
            // A reader that may not open the lock file for writing, such as a command inside a
            // harness's sandbox that keeps the data directory read-only, shows the record as it
            // is, as for a lock another process holds.
            Err(SessionError::Io { source, .. })
                if matches!(
                    source.kind(),
                    io::ErrorKind::ReadOnlyFilesystem | io::ErrorKind::PermissionDenied
                ) =>
            {
                return Ok(record.state);
            }
            Err(error) => return Err(error),
        };
        let Some(current) = self.read(&record.id)? else {
            return Ok(record.state);
        };
        if !is_owned(current.state) {
            return Ok(current.state);
        }
        Ok(self.released_state(&current))
    }

    /// The state of the session of `record` once its owner is gone: `idle` when it has a
    /// conversation to resume and `unavailable` otherwise. Whoever holds the session's lock may
    /// use it for a record that still names an owner.
    pub fn released_state(&self, record: &SessionRecord) -> SessionState {
        if self.has_conversation(record) {
            SessionState::Idle
        } else {
            SessionState::Unavailable
        }
    }

    /// Whether the session of `record` has a conversation to resume: the harness confirmed one,
    /// or the transcript the record names is a regular file in the session's harness home, which
    /// a harness can write before its owner records it.
    fn has_conversation(&self, record: &SessionRecord) -> bool {
        record.resumable
            || record
                .conversation
                .as_ref()
                .and_then(|conversation| conversation.path.as_deref())
                .is_some_and(|path| {
                    is_file_in(
                        Path::new(path),
                        &home_dir(self.data_dir(), record.home_id()),
                    )
                })
    }
}

/// Whether a session in `state` has an owner, which may have died.
fn is_owned(state: SessionState) -> bool {
    matches!(state, SessionState::Creating | SessionState::Active)
}

/// Whether `path` is a regular file inside the directory `dir`, with every link and `..` of both
/// resolved; a failure to tell counts as no.
pub fn is_file_in(path: &Path, dir: &Path) -> bool {
    // A relative path would be resolved against this process's current directory, which says
    // nothing about where the harness wrote.
    if !path.is_absolute() {
        return false;
    }
    let (Ok(path), Ok(dir)) = (fs::canonicalize(path), fs::canonicalize(dir)) else {
        return false;
    };
    path.starts_with(&dir) && fs::metadata(&path).is_ok_and(|metadata| metadata.is_file())
}

/// The directory of the control sockets of owners under the data directory `data_dir`:
/// `<data>/run/sock`.
pub fn socket_dir(data_dir: &Path) -> PathBuf {
    Layout::new(data_dir).sockets()
}

/// The fallback directory of the control sockets of owners under the data directory `data_dir`,
/// for when [`socket_dir`] makes a socket path too long: `<fallback_root>/pandra-<uid>`, where
/// `uid` owns the data directory. Only a directory that [`is_socket_path`] accepts may hold
/// sockets.
///
/// # Errors
///
/// [`SessionError::Io`] when the data directory's owner cannot be read.
pub fn fallback_socket_dir(data_dir: &Path, fallback_root: &Path) -> Result<PathBuf, SessionError> {
    let data = fs::metadata(data_dir).map_err(io_error(data_dir))?;
    Ok(fallback_dir(fallback_root, data.uid()))
}

/// Whether `path` is where an owner under the data directory `data_dir` puts its control socket.
///
/// That is a file named by 12 lowercase hex digits and `.sock`, directly in [`socket_dir`] or in
/// [`fallback_socket_dir`]. The fallback directory counts only while it is a directory, not a
/// link, owned by the data directory's owner, with mode 0700, because others can create entries
/// in `fallback_root`. Directories are compared as written, so a path through `..` is never one
/// of them. A connect follows links, and an agent can write under the data directory, so neither
/// `<data>/run`, [`socket_dir`], nor the file itself may be a link, and a file that is there must
/// be a socket; one that is not there yet is accepted, for an owner to bind.
pub fn is_socket_path(data_dir: &Path, fallback_root: &Path, path: &Path) -> bool {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return false;
    };
    if !is_socket_name(name) {
        return false;
    }
    if dir == socket_dir(data_dir) {
        return pandra_fs::check_own_dir(data_dir, dir).is_ok() && is_socket_or_missing(path);
    }
    let Ok(data) = fs::metadata(data_dir) else {
        return false;
    };
    dir == fallback_dir(fallback_root, data.uid())
        && fs::symlink_metadata(dir).is_ok_and(|metadata| {
            metadata.is_dir()
                && metadata.uid() == data.uid()
                && metadata.permissions().mode() & 0o777 == FALLBACK_DIR_MODE
        })
        && is_socket_or_missing(path)
}

/// Whether `path` is a socket, not a link to one, or nothing at all.
fn is_socket_or_missing(path: &Path) -> bool {
    match fs::symlink_metadata(path) {
        Ok(metadata) => metadata.file_type().is_socket(),
        Err(error) => error.kind() == io::ErrorKind::NotFound,
    }
}

/// The fallback socket directory of the user `uid` under `fallback_root`.
fn fallback_dir(fallback_root: &Path, uid: u32) -> PathBuf {
    fallback_root.join(format!("pandra-{uid}"))
}

/// Whether `name` is a control socket's file name: 12 lowercase hex digits and `.sock`.
fn is_socket_name(name: &OsStr) -> bool {
    name.to_str()
        .and_then(|name| name.strip_suffix(".sock"))
        .is_some_and(|digits| pandra_package::is_lower_hex(digits, SOCKET_NAME_DIGITS))
}
