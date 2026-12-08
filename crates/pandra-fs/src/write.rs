//! File writes that never leave a partly written file in place.

use std::ffi::OsString;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};

use thiserror::Error;

/// A file operation failed.
///
/// The message names the operation, never the path: the path is in a field, and the crate that
/// reports the error shows it escaped. The operating system's reason is the source.
#[derive(Debug, Error)]
pub enum FsError {
    /// [`create_new`] or [`create_append`] found the path taken.
    #[error("the file already exists")]
    Exists {
        /// The path that exists.
        path: PathBuf,
    },
    /// Any other failure; the operating system's error is the source.
    #[error("cannot {operation}")]
    Io {
        /// What was being done, such as `create the file`.
        operation: &'static str,
        /// The path the operation was on.
        path: PathBuf,
        /// The operating system's error.
        source: io::Error,
    },
}

impl FsError {
    /// The path the failed operation was on.
    pub fn path(&self) -> &Path {
        match self {
            Self::Exists { path } | Self::Io { path, .. } => path,
        }
    }
}

/// Wraps an operating system error from `operation` on `path`.
pub(crate) fn io_error(operation: &'static str, path: &Path) -> impl FnOnce(io::Error) -> FsError {
    let path = path.to_path_buf();
    move |source| FsError::Io {
        operation,
        path,
        source,
    }
}

/// The directory that holds `path`: `.` for a bare file name.
fn directory_of(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn sync_directory(directory: &Path) -> Result<(), FsError> {
    File::open(directory)
        .and_then(|handle| handle.sync_all())
        .map_err(io_error("sync the directory", directory))
}

/// Flushes `file` (a regular file or directory handle) out of the operating system's cache so a
/// following [`File::sync_all`] on the same file system makes it durable.
///
/// On macOS, [`File::sync_all`] invokes `F_FULLFSYNC`, which flushes the storage device's entire
/// write cache on every call. Flushing each entry of a staged tree with `fsync` and ending with
/// one [`File::sync_all`] on the tree's root gives the same durability without paying a full
/// device cache flush per file. On other platforms, this calls [`File::sync_all`].
///
/// # Errors
///
/// Any operating system error from syncing `file`.
pub fn sync_before_barrier(file: &File) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        rustix::fs::fsync(file).map_err(io::Error::from)
    }
    #[cfg(not(target_os = "macos"))]
    {
        file.sync_all()
    }
}

/// Flushes `file` to the drive with a barrier that orders it after every write flushed before it,
/// without waiting for the drive to empty its cache.
///
/// On macOS this is `F_BARRIERFSYNC`. A volume without the barrier must not fail every write of a
/// live run, so a barrier that returns an error flushes the file with [`File::sync_all`]
/// (`F_FULLFSYNC`) instead. On other platforms this calls [`File::sync_all`].
fn sync_ordered(file: &File) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        match nix::fcntl::fcntl(file, nix::fcntl::FcntlArg::F_BARRIERFSYNC) {
            Ok(_) => Ok(()),
            Err(_) => file.sync_all(),
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        file.sync_all()
    }
}

/// Makes durable every write flushed before it on the device that holds `path`.
///
/// On macOS this opens `path` and flushes the device's write cache with `F_FULLFSYNC`, which
/// makes the writes of [`write_atomic_ordered`] before it durable. On other platforms it does
/// nothing and opens nothing, since `fsync` already empties the device's cache there.
///
/// # Errors
///
/// [`FsError::Io`] when `path` cannot be opened or the flush fails.
pub fn flush_device(path: &Path) -> Result<(), FsError> {
    #[cfg(target_os = "macos")]
    {
        File::open(path)
            .and_then(|handle| handle.sync_all())
            .map_err(io_error("flush the device", path))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        Ok(())
    }
}

/// Creates `path` with `mode` and writes `bytes` to it, failing if anything exists there.
///
/// The mode is set when the file is created, so it is never visible with wider permissions; the
/// process's umask can still remove bits. A failed write removes the file again. The file and its
/// directory are synced, so an error from the directory sync means the file exists but its entry
/// may not survive a crash.
///
/// # Errors
///
/// [`FsError::Exists`] when the path is taken, [`FsError::Io`] for any other failure.
pub fn create_new(path: &Path, bytes: &[u8], mode: u32) -> Result<(), FsError> {
    let mut file = open_new(path, mode).map_err(creating(path))?;
    let written = if bytes.is_empty() {
        // An empty file has only metadata. Flush it before the durability barrier on its parent.
        sync_before_barrier(&file)
    } else {
        file.write_all(bytes).and_then(|()| file.sync_all())
    };
    if let Err(source) = written {
        // Best effort: the write error is the one to report.
        let _ = fs::remove_file(path);
        return Err(io_error("write the file", path)(source));
    }
    sync_directory(directory_of(path))
}

/// Creates `path` with `mode` and opens it for appending, failing if anything exists there, a
/// link included, so nothing is ever written through a link or into a file whose wider mode
/// stays.
///
/// The mode is set when the file is created; the process's umask can still remove bits.
///
/// # Errors
///
/// [`FsError::Exists`] when the path is taken, [`FsError::Io`] for any other failure.
pub fn create_append(path: &Path, mode: u32) -> Result<File, FsError> {
    OpenOptions::new()
        .append(true)
        .create_new(true)
        .mode(mode)
        .open(path)
        .map_err(creating(path))
}

/// The error of creating `path` new: [`FsError::Exists`] when the path is taken.
fn creating(path: &Path) -> impl FnOnce(io::Error) -> FsError {
    move |source| {
        if source.kind() == io::ErrorKind::AlreadyExists {
            FsError::Exists {
                path: path.to_path_buf(),
            }
        } else {
            io_error("create the file", path)(source)
        }
    }
}

/// Distinguishes the temporary files of one process.
static COUNTER: AtomicU64 = AtomicU64::new(0);

/// How many temporary names are tried before giving up on a directory full of stale ones.
const TEMPORARY_ATTEMPTS: u32 = 16;

/// Replaces `path` with `bytes`, so that a reader sees the old file or the new one, never a mix.
///
/// The bytes go to a temporary file in the same directory, created with `mode`, then are synced
/// and renamed over `path`, and the directory is synced. The temporary file is removed on failure,
/// and only a temporary this call created is ever removed. If `path` is a symbolic link, the link
/// is replaced and its target is left untouched.
///
/// An error from the directory sync comes after the rename: the new content is in place but may
/// not be durable yet.
///
/// # Errors
///
/// [`FsError::Io`] when `path` has no normal final file name, or when any step fails. Errors name
/// `path`, not the temporary file.
pub fn write_atomic(path: &Path, bytes: &[u8], mode: u32) -> Result<(), FsError> {
    replace_file(path, bytes, mode, Durability::Synced)
}

/// Replaces `path` by rename, with the same link and temporary-file handling as
/// [`write_atomic`]. Use only for files whose expected contents are checked and regenerated
/// when needed: a power loss may lose the replacement or its contents.
///
/// # Errors
///
/// [`FsError::Io`] when `path` has no normal final file name or the replacement fails.
pub fn write_atomic_unsynced(path: &Path, bytes: &[u8], mode: u32) -> Result<(), FsError> {
    replace_file(path, bytes, mode, Durability::Unsynced)
}

/// Replaces `path` as [`write_atomic`] does, but orders the new content after every earlier
/// flushed write instead of waiting for the drive to make it durable.
///
/// On macOS the temporary file is flushed with `F_BARRIERFSYNC`, or with [`File::sync_all`] when
/// the barrier returns an error, and the directory, after the rename, with
/// [`sync_before_barrier`]. On a volume that implements the barrier (APFS and HFS+), a power loss
/// leaves the old content or the new one, never a damaged file, and the new content is durable
/// once a later [`flush_device`] on the same device returns. On other platforms this is
/// [`write_atomic`].
///
/// # Errors
///
/// As [`write_atomic`].
pub fn write_atomic_ordered(path: &Path, bytes: &[u8], mode: u32) -> Result<(), FsError> {
    replace_file(path, bytes, mode, Durability::Ordered)
}

#[derive(Clone, Copy)]
enum Durability {
    Synced,
    Ordered,
    Unsynced,
}

fn replace_file(
    path: &Path,
    bytes: &[u8],
    mode: u32,
    durability: Durability,
) -> Result<(), FsError> {
    let directory = directory_of(path);
    let Some(file_name) = path.file_name() else {
        return Err(io_error("use the path", path)(io::Error::new(
            io::ErrorKind::InvalidInput,
            "it has no final file name",
        )));
    };

    let mut attempts = 0;
    let (temporary, mut file) = loop {
        let mut name = OsString::from(".");
        name.push(file_name);
        name.push(format!(
            ".{}.{}.tmp",
            process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let temporary = directory.join(name);
        match open_new(&temporary, mode) {
            Ok(file) => break (temporary, file),
            // Someone else's file (a stale one, or another writer's): leave it and try the next.
            Err(error)
                if error.kind() == io::ErrorKind::AlreadyExists
                    && attempts + 1 < TEMPORARY_ATTEMPTS =>
            {
                attempts += 1;
            }
            Err(error) => return Err(io_error("create the temporary file", path)(error)),
        }
    };

    let result = (|| {
        file.write_all(bytes)
            .map_err(io_error("write the temporary file", path))?;
        match durability {
            Durability::Synced => file.sync_all(),
            Durability::Ordered => sync_ordered(&file),
            Durability::Unsynced => Ok(()),
        }
        .map_err(io_error("sync the temporary file", path))?;
        drop(file);
        fs::rename(&temporary, path).map_err(io_error("replace the file", path))?;
        match durability {
            Durability::Synced => sync_directory(directory),
            Durability::Ordered => File::open(directory)
                .and_then(|handle| sync_before_barrier(&handle))
                .map_err(io_error("sync the directory", directory)),
            Durability::Unsynced => Ok(()),
        }
    })();
    if result.is_err() {
        // Harmless after a rename that succeeded: nothing is left to remove.
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn open_new(path: &Path, mode: u32) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)
}

/// `error`'s message followed by each of its causes, joined with `: `.
pub fn error_chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut message = error.to_string();
    for cause in std::iter::successors(error.source(), |&cause| cause.source()) {
        message.push_str(": ");
        message.push_str(&cause.to_string());
    }
    message
}

/// Creates the directory `path` and its missing parents, each with mode 0700, the user's only;
/// the process's umask can still remove bits.
///
/// # Errors
///
/// The error of creating a directory.
pub fn create_private_dirs(path: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(path)
}

/// Removes the file at `path`, and says whether there was one to remove.
///
/// # Errors
///
/// The error of removing the file, other than its absence.
pub fn remove_file_if_present(path: &Path) -> io::Result<bool> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use pandra_test_support::TempDir;

    use super::*;

    fn entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .expect("list the directory")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }

    type Writer = fn(&Path, &[u8], u32) -> Result<(), FsError>;

    const WRITERS: [(&str, Writer); 2] = [
        ("write_atomic", write_atomic),
        ("write_atomic_ordered", write_atomic_ordered),
    ];

    #[test]
    fn durable_and_ordered_writes_replace_a_file_and_leave_nothing_else() {
        for (name, writer) in WRITERS {
            let dir = TempDir::new();
            let path = dir.path().join("a.txt");
            fs::write(&path, "old").expect("seed");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("seed mode");
            writer(&path, b"new", 0o600).expect(name);
            assert_eq!(fs::read(&path).expect("read"), b"new", "{name}");
            let mode = fs::metadata(&path).expect("metadata").permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "{name}");
            assert_eq!(entries(dir.path()), ["a.txt"], "{name}");
        }
    }

    #[test]
    fn a_failing_rename_leaves_the_directory_as_it_was() {
        let dir = TempDir::new();
        let target = dir.path().join("target");
        fs::create_dir(&target).expect("create the directory in the way");
        let error = write_atomic(&target, b"x", 0o600).expect_err("a directory cannot be replaced");
        assert!(matches!(error, FsError::Io { .. }), "{error}");
        assert_eq!(error.path(), target);
        assert_eq!(entries(dir.path()), ["target"]);
    }

    #[test]
    fn create_new_refuses_an_existing_path_and_keeps_its_content() {
        let dir = TempDir::new();
        let path = dir.path().join("a.txt");
        create_new(&path, b"first", 0o600).expect("create");
        let mode = fs::metadata(&path).expect("metadata").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);

        let error = create_new(&path, b"second", 0o600).expect_err("exists");
        assert!(matches!(error, FsError::Exists { .. }), "{error}");
        assert_eq!(error.path(), path);
        assert_eq!(fs::read(&path).expect("read"), b"first");
    }

    #[test]
    fn messages_do_not_contain_the_path() {
        let dir = TempDir::new();
        let path = dir.path().join("a.txt");
        create_new(&path, b"x", 0o600).expect("create");
        let error = create_new(&path, b"y", 0o600).expect_err("exists");
        assert!(!error.to_string().contains("a.txt"), "{error}");
        let missing = dir.path().join("no-such-dir").join("f");
        let error = create_new(&missing, b"y", 0o600).expect_err("missing directory");
        assert!(!error.to_string().contains("no-such-dir"), "{error}");
    }

    #[test]
    fn write_atomic_keeps_a_temporary_it_did_not_create() {
        let dir = TempDir::new();
        let path = dir.path().join("a.txt");
        // The next candidate names, as a stale file or another writer's temporary would hold them.
        // Other tests share the counter, so plant a range that covers what this call can reach.
        let start = COUNTER.load(Ordering::Relaxed);
        let planted: Vec<PathBuf> = (start..start + 8)
            .map(|count| {
                dir.path()
                    .join(format!(".a.txt.{}.{count}.tmp", process::id()))
            })
            .collect();
        for candidate in &planted {
            fs::write(candidate, "foreign").expect("plant");
        }
        write_atomic(&path, b"new", 0o600).expect("write succeeds around the planted names");
        assert_eq!(fs::read(&path).expect("read"), b"new");
        for candidate in &planted {
            assert_eq!(fs::read(candidate).expect("survives"), b"foreign");
        }
    }

    #[test]
    fn ordered_and_durable_writes_replace_a_link_not_its_target() {
        for (name, writer) in WRITERS {
            let dir = TempDir::new();
            let target = dir.path().join("target");
            let link = dir.path().join("link");
            fs::write(&target, "old").expect("seed");
            std::os::unix::fs::symlink(&target, &link).expect("link");
            writer(&link, b"new", 0o600).expect(name);
            assert_eq!(fs::read(&target).expect("read"), b"old", "{name}");
            assert_eq!(fs::read(&link).expect("read"), b"new", "{name}");
            let metadata = fs::symlink_metadata(&link).expect("metadata");
            assert!(!metadata.is_symlink(), "{name}");
        }
    }

    #[test]
    fn write_atomic_rejects_a_path_without_a_file_name() {
        for path in ["/", "..", "dir/.."] {
            let error = write_atomic(Path::new(path), b"x", 0o600).expect_err(path);
            assert!(matches!(error, FsError::Io { .. }), "{path}: {error}");
            assert_eq!(error.path(), Path::new(path));
        }
    }

    #[test]
    fn a_temporary_creation_error_names_the_target() {
        let dir = TempDir::new();
        let path = dir.path().join("missing").join("a.txt");
        let error = write_atomic(&path, b"x", 0o600).expect_err("no directory");
        assert_eq!(error.path(), path);
    }
}
