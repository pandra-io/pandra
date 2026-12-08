//! Advisory lock files with `flock` semantics, and the order of the two locks that are waited for.
//!
//! A lock belongs to an open file, not to a process: two opens of one lock file exclude each
//! other even inside one process. Lock files are opened with close-on-exec, and a lock is unlocked
//! explicitly when it is dropped, because closing releases a lock only with the last descriptor of
//! its open file, and a child process that another thread is starting holds a copy of every
//! descriptor until it executes its program. The lock files of a [`LockDir`] are
//! never renamed or deleted, so every process locks the same file. A lock file that its holder
//! deletes when the thing it guards is gone is tried with [`try_lock_existing`], which never
//! creates one: a process that opened the file before the deletion locks a file nobody else can
//! open any more, and one that comes later finds nothing.
//!
//! Named locks ([`LockDir::named`]) guard one thing each, such as a project or a cache repository.
//! The waited-for locks are taken in this order: named locks, then the configuration lock, then the
//! store-wide lock; nothing takes a named lock while it holds the configuration lock or the
//! store-wide lock.
//!
//! The configuration lock and the store-wide lock are waited for, always in that order. Taking
//! the configuration lock borrows the [`LockDir`] mutably, which a held [`StoreLock`] forbids, so
//! the order holds at compile time:
//!
//! ```no_run
//! # async fn order(dir: &std::path::Path, config: &std::path::Path) -> Result<(), pandra_fs::FsError> {
//! let mut locks = pandra_fs::LockDir::open(dir)?;
//! let config = locks.configuration(config, || {}).await?;
//! let store = locks.store(|| {}).await?;
//! # drop((store, config));
//! # Ok(())
//! # }
//! ```
//!
//! ```compile_fail,E0502
//! # async fn order(dir: &std::path::Path, config: &std::path::Path) -> Result<(), pandra_fs::FsError> {
//! let mut locks = pandra_fs::LockDir::open(dir)?;
//! let store = locks.store(|| {}).await?;
//! let config = locks.configuration(config, || {}).await?;
//! # drop((store, config));
//! # Ok(())
//! # }
//! ```

use std::fs::{File, TryLockError};
use std::io;
use std::marker::PhantomData;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Component, Path, PathBuf};
use std::{fs, thread};

use sha2::Digest as _;

use crate::blob::to_hex;
use crate::planted::{OpenMode, Opened, open_regular};
use crate::write::{FsError, create_private_dirs, io_error};

/// The permissions of a lock file, which has no content: the owner's only.
const FILE_MODE: u16 = 0o600;

/// The store-wide lock's file in the lock directory.
const STORE_LOCK: &str = "store.lock";

/// The longest name a named lock may have.
const MAX_NAME_LEN: usize = 128;

/// A directory of lock files, opened once per operation.
#[derive(Debug)]
pub struct LockDir {
    path: PathBuf,
}

impl LockDir {
    /// Opens the lock directory at `path`, creating it and its missing parents with mode 0700.
    ///
    /// # Errors
    ///
    /// [`FsError::Io`] when the directory cannot be created.
    pub fn open(path: &Path) -> Result<Self, FsError> {
        create_private_dirs(path).map_err(io_error("create the lock directory", path))?;
        Ok(Self {
            path: path.to_path_buf(),
        })
    }

    /// Takes the lock that Pandra's writes to the configuration file `config_file` hold, waiting
    /// for it without blocking the executor thread.
    ///
    /// The lock file's name is the SHA-256 of `config_file` normalized lexically, with its deepest
    /// existing ancestor canonicalized and the rest appended, so every spelling of one file shares
    /// a lock, and a file whose directory does not exist yet has one that stays the same once it
    /// is created. When another holder has the lock, `on_wait` runs once before the wait begins.
    ///
    /// It takes `&mut self` only so that it cannot be called while a [`StoreLock`] borrows this
    /// directory.
    ///
    /// # Errors
    ///
    /// [`FsError::Io`] when `config_file` is not absolute, or when the lock file cannot be opened
    /// or locked.
    pub async fn configuration(
        &mut self,
        config_file: &Path,
        on_wait: impl FnOnce(),
    ) -> Result<ConfigLock, FsError> {
        let name = format!("config-{}.lock", configuration_key(config_file)?);
        let lock = wait_for_lock(&self.path.join(name), on_wait).await?;
        Ok(ConfigLock { _lock: lock })
    }

    /// Takes the lock named `name`, waiting for it without blocking the executor thread.
    ///
    /// The lock file is `<lock dir>/<name>.lock`. When another holder has the lock, `on_wait`
    /// runs once before the wait begins. Like [`LockDir::configuration`], it takes `&mut self` so
    /// that it cannot be called while a [`StoreLock`] borrows this directory.
    ///
    /// # Errors
    ///
    /// [`FsError::Io`] when the lock file cannot be opened or locked.
    ///
    /// # Panics
    ///
    /// When `name` is empty, longer than 128 characters, or has a character other than `a` to
    /// `z`, `0` to `9`, and `-`: names are chosen by the caller, never by input.
    pub async fn named(
        &mut self,
        name: &str,
        on_wait: impl FnOnce(),
    ) -> Result<NamedLock, FsError> {
        assert!(
            (1..=MAX_NAME_LEN).contains(&name.len())
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'),
            "a lock name is 1 to 128 characters from [a-z0-9-]: {name:?}"
        );
        let file = wait_for_lock(&self.path.join(format!("{name}.lock")), on_wait).await?;
        Ok(NamedLock { _lock: file })
    }

    /// Takes the store-wide lock, waiting for it without blocking the executor thread.
    ///
    /// Nothing may wait while holding it. When another holder has the lock, `on_wait` runs once
    /// before the wait begins.
    ///
    /// # Errors
    ///
    /// [`FsError::Io`] when the lock file cannot be opened or locked.
    pub async fn store(&self, on_wait: impl FnOnce()) -> Result<StoreLock<'_>, FsError> {
        let lock = wait_for_lock(&self.path.join(STORE_LOCK), on_wait).await?;
        Ok(StoreLock {
            _lock: lock,
            _dir: PhantomData,
        })
    }
}

/// The configuration lock, released when dropped.
#[derive(Debug)]
#[must_use = "the lock is released when it is dropped"]
pub struct ConfigLock {
    _lock: Locked,
}

/// A lock taken by name with [`LockDir::named`], released when dropped.
#[derive(Debug)]
#[must_use = "the lock is released when it is dropped"]
pub struct NamedLock {
    _lock: Locked,
}

/// The store-wide lock, released when dropped; it borrows its [`LockDir`] so that the
/// configuration lock cannot be taken after it.
#[derive(Debug)]
#[must_use = "the lock is released when it is dropped"]
pub struct StoreLock<'dir> {
    _lock: Locked,
    _dir: PhantomData<&'dir LockDir>,
}

/// A lock taken by [`try_lock_file`], released when dropped.
#[derive(Debug)]
#[must_use = "the lock is released when it is dropped"]
pub struct HeldLock {
    _lock: Locked,
}

/// A locked file, unlocked when dropped whatever other descriptors of it are still open.
#[derive(Debug)]
struct Locked(File);

impl Drop for Locked {
    fn drop(&mut self) {
        // Closing the file releases the lock anyway once no other descriptor of it is left.
        let _ = self.0.unlock();
    }
}

/// Tries to lock the file at `path`, creating it with mode 0600 if needed, and never waits.
///
/// # Errors
///
/// [`FsError::Io`] when the file cannot be opened, or locking fails for a reason other than
/// another holder.
pub fn try_lock_file(path: &Path) -> Result<Option<HeldLock>, FsError> {
    let file = open_lock_file(path)?;
    Ok(try_lock(&file, path)?.then(|| HeldLock {
        _lock: Locked(file),
    }))
}

/// Tries to lock the existing file at `path`, never creating it and never waiting.
///
/// `None` when there is no file at `path`; `Some(None)` when another open file holds the lock.
///
/// # Errors
///
/// [`FsError::Io`] when the file cannot be opened for a reason other than its absence, is not a
/// regular file, or locking fails for a reason other than another holder.
pub fn try_lock_existing(path: &Path) -> Result<Option<Option<HeldLock>>, FsError> {
    // Opened for writing like every lock file, because a file system that emulates `flock` with
    // record locks needs it for an exclusive lock; a FIFO or a link planted in its place is
    // refused rather than waited on or followed.
    let file = match open_regular(path, OpenMode::Write)? {
        Opened::File(file) => file,
        Opened::Missing => return Ok(None),
        Opened::NotRegular => return Err(not_regular(path)),
    };
    Ok(Some(try_lock(&file, path)?.then(|| HeldLock {
        _lock: Locked(file),
    })))
}

/// Opens the lock file at `path`, creating it, and refusing a FIFO or a link in its place.
fn open_lock_file(path: &Path) -> Result<File, FsError> {
    match open_regular(path, OpenMode::CreateWrite(FILE_MODE))? {
        Opened::File(file) => Ok(file),
        Opened::Missing => Err(io_error("open the lock file", path)(
            io::ErrorKind::NotFound.into(),
        )),
        Opened::NotRegular => Err(not_regular(path)),
    }
}

/// The error of a lock path where something other than a regular file stands.
fn not_regular(path: &Path) -> FsError {
    io_error("open the lock file", path)(io::Error::other("it is not a regular file"))
}

/// Whether the lock on `file` was taken; `false` when another open file holds it.
fn try_lock(file: &File, path: &Path) -> Result<bool, FsError> {
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(source)) => Err(io_error("lock the file", path)(source)),
    }
}

/// Locks the file at `path`, waiting on a thread of its own when another holder has it.
///
/// The executor thread only polls: the blocking `File::lock` runs on a std thread started for
/// the wait, which hands the lock back. If this future is dropped first, the thread still takes
/// the lock and then drops it, which releases it.
async fn wait_for_lock(path: &Path, on_wait: impl FnOnce()) -> Result<Locked, FsError> {
    let file = open_lock_file(path)?;
    if try_lock(&file, path)? {
        return Ok(Locked(file));
    }
    on_wait();
    let (sender, receiver) = tokio::sync::oneshot::channel();
    thread::Builder::new()
        .name("pandra-lock-wait".to_owned())
        .spawn(move || {
            // A closed receiver drops the result, and with it the file and its lock.
            let _ = sender.send(file.lock().map(|()| Locked(file)));
        })
        .map_err(io_error("start waiting for the lock", path))?;
    receiver
        .await
        .unwrap_or_else(|_| Err(io::Error::other("the wait ended without the lock")))
        .map_err(io_error("lock the file", path))
}

/// The hex SHA-256 that names the configuration lock of `config_file`.
fn configuration_key(config_file: &Path) -> Result<String, FsError> {
    if !config_file.is_absolute() {
        return Err(io_error("use the configuration path", config_file)(
            io::Error::new(io::ErrorKind::InvalidInput, "it is not absolute"),
        ));
    }
    let mut normalized = PathBuf::new();
    for component in config_file.components() {
        match component {
            Component::ParentDir => {
                normalized.pop();
            }
            Component::CurDir => {}
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                normalized.push(component);
            }
        }
    }
    // The root always exists, so only a failure to resolve even that keeps the lexical form.
    let key = normalized
        .ancestors()
        .find_map(|ancestor| {
            let mut key = fs::canonicalize(ancestor).ok()?;
            let rest = normalized
                .strip_prefix(ancestor)
                .expect("an ancestor is a prefix of its path");
            // Components, not `join`, so that an empty rest adds no trailing separator.
            key.extend(rest.components());
            Some(key)
        })
        .unwrap_or_else(|| normalized.clone());
    Ok(to_hex(&sha2::Sha256::digest(key.as_os_str().as_bytes())))
}

#[cfg(test)]
mod tests {
    use pandra_test_support::TempDir;

    use super::*;

    #[test]
    fn dropping_releases_a_lock_whose_descriptor_was_copied() {
        let dir = TempDir::new();
        let path = dir.path().join("session.lock");
        let held = try_lock_file(&path).expect("try the lock").expect("free");
        // Setup only: retain the open file description as a child does before exec.
        let HeldLock {
            _lock: Locked(file),
        } = &held;
        let copy = file.try_clone().expect("copy the descriptor");

        drop(held);

        assert!(
            try_lock_file(&path).expect("try the lock").is_some(),
            "the copy does not keep the lock"
        );
        drop(copy);
    }
}
