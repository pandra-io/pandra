//! Files and directories that something else may have planted in Pandra's directories: an agent
//! that can write the data directory could put a link there to send an operation elsewhere, or a
//! FIFO to make it wait. These open and check them without ever following a link or waiting.

use std::fs::File;
use std::io;
use std::os::fd::AsFd;
use std::path::{Component, Path};

use rustix::fs::{AtFlags, CWD, FileType, Mode, OFlags, RawMode};
use rustix::io::Errno;

use crate::write::{FsError, io_error};

/// How [`open_regular`] opens a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenMode {
    /// For reading.
    Read,
    /// For writing, without truncating.
    Write,
    /// For appending; a missing file is not created.
    Append,
    /// For writing, without truncating, created with the permissions `mode` when it is missing.
    /// Permission bits fit in `u16`, which is `mode_t` on macOS.
    CreateWrite(u16),
}

/// What [`open_regular`] found at a path.
#[derive(Debug)]
pub enum Opened {
    /// A regular file, open.
    File(File),
    /// Nothing.
    Missing,
    /// Something else, such as a link or a FIFO, which was neither followed nor waited on.
    NotRegular,
}

/// Opens the file at `path` only when it is a regular file: a link is not followed and a FIFO is
/// not waited on, because the open itself refuses them (`O_NOFOLLOW`, `O_NONBLOCK`) and the
/// opened descriptor is checked, so nothing can be swapped in between.
///
/// # Errors
///
/// [`FsError::Io`] when opening fails for another reason than what [`Opened`] reports.
pub fn open_regular(path: &Path, mode: OpenMode) -> Result<Opened, FsError> {
    open_regular_at(CWD, path, path, mode)
}

/// Opens the file at `path`, below the directory `root`, for reading only when it is a regular
/// file and nothing below `root` on the way to it is a link: each directory is opened from the
/// one above it without following a link, so a link swapped in for a directory after `path` was
/// checked is not followed either. `root` itself may be reached through links.
///
/// # Errors
///
/// [`FsError::Io`] when `path` is not below `root`, and when opening fails for another reason
/// than what [`Opened`] reports.
pub fn open_regular_below(root: &Path, path: &Path) -> Result<Opened, FsError> {
    let Some(names) = path.strip_prefix(root).ok().and_then(|below| {
        below
            .components()
            .map(|component| match component {
                Component::Normal(name) => Some(Path::new(name)),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()
    }) else {
        return Err(io_error("open the file", path)(io::Error::other(
            "it is not below the directory it is read from",
        )));
    };
    let Some((file, dirs)) = names.split_last() else {
        return Ok(Opened::NotRegular);
    };
    // A file where a directory is named is not a regular file at `path` either.
    let dir_opened = |errno| match errno {
        Errno::NOTDIR => Ok(Opened::NotRegular),
        errno => opened_of(errno, path),
    };
    // Nothing waits on a FIFO swapped in for a directory either.
    let dir_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let mut dir = match rustix::fs::open(root, dir_flags, Mode::empty()) {
        Ok(dir) => dir,
        Err(errno) => return dir_opened(errno),
    };
    for name in dirs {
        dir = match rustix::fs::openat(&dir, *name, dir_flags | OFlags::NOFOLLOW, Mode::empty()) {
            Ok(next) => next,
            Err(errno) => return dir_opened(errno),
        };
    }
    open_regular_at(&dir, file, path, OpenMode::Read)
}

/// Opens `name` in `dir` as [`open_regular`] opens a path; errors name `path`.
fn open_regular_at(
    dir: impl AsFd,
    name: &Path,
    path: &Path,
    mode: OpenMode,
) -> Result<Opened, FsError> {
    let base = OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let (flags, permissions) = match mode {
        OpenMode::Read => (base | OFlags::RDONLY, 0),
        OpenMode::Write => (base | OFlags::WRONLY, 0),
        OpenMode::Append => (base | OFlags::WRONLY | OFlags::APPEND, 0),
        OpenMode::CreateWrite(permissions) => (base | OFlags::WRONLY | OFlags::CREATE, permissions),
    };
    let file = match rustix::fs::openat(dir, name, flags, Mode::from(RawMode::from(permissions))) {
        Ok(descriptor) => File::from(descriptor),
        Err(errno) => return opened_of(errno, path),
    };
    let metadata = file.metadata().map_err(io_error("open the file", path))?;
    Ok(if metadata.is_file() {
        Opened::File(file)
    } else {
        Opened::NotRegular
    })
}

/// What a failed open of `path` found: nothing, something that is not a regular file, or an
/// error.
fn opened_of(errno: Errno, path: &Path) -> Result<Opened, FsError> {
    match errno {
        Errno::NOENT => Ok(Opened::Missing),
        // A link, or a FIFO with nobody reading it.
        Errno::LOOP | Errno::NXIO => Ok(Opened::NotRegular),
        errno => Err(io_error("open the file", path)(errno.into())),
    }
}

/// Whether `dir` and every directory between `root` and it are real directories, not links:
/// `false` when one of them is missing, so there is nothing in `dir` to act on.
///
/// # Errors
///
/// [`FsError::Io`] when one of them is a link or a file, or cannot be inspected, and when `dir`
/// is not below `root`.
pub fn check_own_dir(root: &Path, dir: &Path) -> Result<bool, FsError> {
    let refused = |path: &Path| {
        io_error("use the directory", path)(io::Error::other(
            "it is a link or a file, not a directory",
        ))
    };
    let Ok(below) = dir.strip_prefix(root) else {
        return Err(refused(dir));
    };
    let mut path = root.to_path_buf();
    for component in below.components() {
        let Component::Normal(name) = component else {
            return Err(refused(dir));
        };
        path.push(name);
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => return Err(refused(&path)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(io_error("inspect the directory", &path)(error)),
        }
    }
    Ok(true)
}

/// Which of `names` are directories, not links, in `dir`, below `root`: `dir` is opened from
/// `root` one directory at a time without following a link, and each name is looked up in the
/// opened `dir`, so a link swapped in after a look sends no later look elsewhere. `None` when `dir`
/// or a directory above it is missing.
///
/// # Errors
///
/// [`FsError::Io`] when one of the directories is a link or a file, or cannot be opened, and when
/// `dir` is not below `root`.
pub fn dirs_in_own_dir(
    root: &Path,
    dir: &Path,
    names: &[&str],
) -> Result<Option<Vec<bool>>, FsError> {
    let refused = || {
        io_error("use the directory", dir)(io::Error::other(
            "it is a link or a file, not a directory",
        ))
    };
    let Ok(below) = dir.strip_prefix(root) else {
        return Err(refused());
    };
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let failed = |errno: Errno| match errno {
        Errno::NOENT => Ok(None),
        Errno::LOOP | Errno::NOTDIR => Err(refused()),
        errno => Err(io_error("use the directory", dir)(errno.into())),
    };
    let mut opened = match rustix::fs::open(root, flags, Mode::empty()) {
        Ok(opened) => opened,
        Err(errno) => return failed(errno),
    };
    for component in below.components() {
        let Component::Normal(name) = component else {
            return Err(refused());
        };
        opened = match rustix::fs::openat(&opened, name, flags | OFlags::NOFOLLOW, Mode::empty()) {
            Ok(next) => next,
            Err(errno) => return failed(errno),
        };
    }
    let is_dir = |name: &&str| {
        rustix::fs::statat(&opened, *name, AtFlags::SYMLINK_NOFOLLOW)
            .is_ok_and(|stat| FileType::from_raw_mode(stat.st_mode).is_dir())
    };
    Ok(Some(names.iter().map(is_dir).collect()))
}
