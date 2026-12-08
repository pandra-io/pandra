//! The store's packages: staged in a temporary directory, published by one rename under the
//! store-wide lock, read back with their digest checked, and removed by renaming them out of the
//! store before their files are deleted.

use std::fs::{self, DirBuilder, OpenOptions, Permissions};
use std::io::{self, Read as _, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};

use pandra_fs::{Dirs, LockDir, OpenMode, Opened, StoreLock};
use pandra_package::{
    Digest, FileMode, INSTRUCTIONS, Limits, MAX_BYTES, MAX_JSON_BYTES, Manifest, Node, OciArtifact,
    Package, PackageError, Tree, TreeError, bundle,
};

use crate::layout::{DIR_MODE, Layout};
use crate::{StoreError, entries, io_error};

/// A stored file that is not executable: read-only for everyone.
const FILE_MODE: u32 = 0o444;

/// A stored executable file: read-only and executable for everyone.
const EXECUTABLE_MODE: u32 = 0o555;

/// A stored directory: read-only and searchable for everyone.
pub(crate) const READ_ONLY_DIR_MODE: u32 = 0o555;

/// A package's top directory while it is renamed: read-only plus the owner's write permission.
/// Linux moves a directory to another parent only when the directory itself is writable, since
/// its `..` entry changes.
const RENAMED_ROOT_MODE: u32 = 0o755;

/// How many temporary names are tried before giving up on a directory full of stale ones.
const CLAIM_ATTEMPTS: u32 = 16;

/// The prefix of a temporary directory a package is written into.
const STAGE_PREFIX: &str = "stage";

/// The prefix of a temporary directory a removed package waits in to be deleted.
const REMOVE_PREFIX: &str = "remove";

/// The manifest's file in a package.
const MANIFEST_FILE: &str = "agent.json";

/// Distinguishes the temporary directories of one process.
static COUNTER: AtomicU64 = AtomicU64::new(0);

/// The packages under one data directory.
#[derive(Debug)]
pub struct Store {
    pub(crate) layout: Layout,
}

impl Store {
    /// Opens the store in the data directory of `dirs`, creating the directories it uses with
    /// mode 0700 when they are missing.
    ///
    /// # Errors
    ///
    /// [`StoreError::Io`] when a directory cannot be created.
    pub fn open(dirs: &Dirs) -> Result<Store, StoreError> {
        let layout = Layout::new(dirs.data_dir());
        for dir in [
            layout.packages(),
            layout.references(),
            layout.locks(),
            layout.tmp(),
        ] {
            pandra_fs::create_private_dirs(&dir).map_err(io_error(&dir))?;
        }
        Ok(Self { layout })
    }

    /// The store in the data directory of `dirs` for reading only: nothing is created, and what
    /// is missing reads as empty.
    pub fn read_only(dirs: &Dirs) -> Store {
        Self {
            layout: Layout::new(dirs.data_dir()),
        }
    }

    /// Opens the directory of the lock files, where the store-wide lock is taken.
    ///
    /// # Errors
    ///
    /// [`StoreError::Io`] when the directory cannot be created.
    pub fn lock_dir(&self) -> Result<LockDir, StoreError> {
        Ok(LockDir::open(&self.layout.locks())?)
    }

    /// Writes `tree` into a new directory of `<data>/tmp/` named after `prefix`, which only the
    /// user can enter; the caller removes it, and `system prune` collects what a crash leaves, so
    /// nothing in it is synced.
    ///
    /// # Errors
    ///
    /// [`StoreError::Unpack`] and [`StoreError::Io`] when an entry cannot be created or written;
    /// nothing is left behind.
    pub fn write_temporary(&self, prefix: &str, tree: &Tree) -> Result<PathBuf, StoreError> {
        let dir = claim_temporary(&self.layout.tmp(), prefix)?;
        if let Err(error) = write_tree(&dir, tree, Durability::Unsynced) {
            let _ = remove_tree(&dir);
            return Err(error);
        }
        Ok(dir)
    }

    /// Writes `package` into a new temporary directory, ready for [`Store::publish`]; when the
    /// store already has its digest, nothing is written, and [`Store::publish`] writes it only if
    /// it is removed from the store before then.
    ///
    /// No lock is needed: the directory belongs to this call until it is published or dropped.
    ///
    /// # Errors
    ///
    /// [`StoreError::Unpack`] when a file or directory cannot be created, for example because the
    /// file system treats two of the package's names as one, and [`StoreError::Io`] for any other
    /// failure. Nothing is left behind.
    pub fn stage(&self, package: &Package) -> Result<Staged, StoreError> {
        let digest = package.to_oci().digest();
        let files = match self.package(&digest)? {
            // Equal digests are equal content, so the stored copy is the one published.
            Some(stored) => Files::Held {
                package: Box::new(package.clone()),
                stored,
            },
            None => Files::Written(self.write_staged(package)?),
        };
        Ok(Staged { digest, files })
    }

    /// Writes `package` into a new temporary directory, synced, with its top directory writable
    /// so that it can be renamed into the store.
    fn write_staged(&self, package: &Package) -> Result<StagedDir, StoreError> {
        let staged = StagedDir {
            dir: claim_temporary(&self.layout.tmp(), STAGE_PREFIX)?,
        };
        write_tree(&staged.dir, package.tree(), Durability::Synced)?;
        set_mode(&staged.dir, RENAMED_ROOT_MODE).map_err(io_error(&staged.dir))?;
        Ok(staged)
    }

    /// Publishes `staged` under its digest by renaming its directory into the store, which then
    /// makes it read-only; when the store already has the digest, the staged copy is discarded.
    ///
    /// The directory is complete before the rename, so the store never holds part of a package.
    ///
    /// # Errors
    ///
    /// [`StoreError::Io`] when the rename or a later step fails. A failure after the rename
    /// leaves the package published with its top directory writable by the owner, which changes
    /// nothing about its content.
    pub fn publish(
        &self,
        _lock: &StoreLock<'_>,
        staged: Staged,
    ) -> Result<StoredPackage, StoreError> {
        if let Some(stored) = self.package(&staged.digest)? {
            // Equal digests are equal content, so the copy just staged is removed.
            drop(staged);
            return Ok(stored);
        }
        let Staged { digest, files } = staged;
        let staged = match files {
            Files::Written(staged) => staged,
            // Removed from the store since it was staged: written now, under the lock.
            Files::Held { package, .. } => self.write_staged(&package)?,
        };
        let dir = self.layout.package(&digest);
        fs::rename(&staged.dir, &dir).map_err(io_error(&dir))?;
        set_mode(&dir, READ_ONLY_DIR_MODE).map_err(io_error(&dir))?;
        // Before a record names the package, its directory entry must survive a crash.
        let packages = self.layout.packages();
        sync_dir(&packages).map_err(io_error(&packages))?;
        Ok(StoredPackage { digest, dir })
    }

    /// Looks up the package with `digest`. Its content is checked when it is read, not here.
    ///
    /// # Errors
    ///
    /// [`StoreError::Io`] when the store cannot be read.
    pub fn package(&self, digest: &Digest) -> Result<Option<StoredPackage>, StoreError> {
        let dir = self.layout.package(digest);
        match fs::symlink_metadata(&dir) {
            Ok(_) => Ok(Some(StoredPackage {
                digest: *digest,
                dir,
            })),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(io_error(&dir)(error)),
        }
    }

    /// The digest of every stored package, from the names of their directories; anything else
    /// in the directory is left out.
    ///
    /// # Errors
    ///
    /// [`StoreError::Io`] when the store cannot be listed.
    pub fn digests(&self, _lock: &StoreLock<'_>) -> Result<Vec<Digest>, StoreError> {
        let dir = self.layout.packages();
        let mut digests = entries(&dir, |hex| format!("sha256:{hex}").parse::<Digest>().ok())
            .map_err(io_error(&dir))?;
        digests.sort_unstable();
        Ok(digests)
    }

    /// Renames the package with `digest` out of the store, so it is gone at once; the returned
    /// [`PendingRemoval`] deletes its files after the lock is released.
    ///
    /// The caller has checked, under the same lock, that nothing refers to the package.
    pub(crate) fn delete_package(
        &self,
        _lock: &StoreLock<'_>,
        digest: &Digest,
    ) -> Result<PendingRemoval, StoreError> {
        let dir = self.layout.package(digest);
        set_mode(&dir, RENAMED_ROOT_MODE).map_err(io_error(&dir))?;
        let removed = claim_temporary(&self.layout.tmp(), REMOVE_PREFIX)?;
        // The rename replaces the empty directory just claimed, so it cannot land on anything
        // another process uses.
        if let Err(error) = fs::rename(&dir, &removed) {
            // Best effort: the rename's error is the one to report.
            let _ = fs::remove_dir(&removed);
            return Err(io_error(&dir)(error));
        }
        Ok(PendingRemoval {
            package: StoredPackage {
                digest: *digest,
                dir: removed,
            },
        })
    }
}

/// Creates a new, empty directory in `tmp` named after `prefix`, the process, and a counter that
/// every user of `tmp/` in this process shares.
pub(crate) fn claim_temporary(tmp: &Path, prefix: &str) -> Result<PathBuf, StoreError> {
    let mut attempts = 0;
    loop {
        let count = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = tmp.join(format!("{prefix}-{}-{count}", process::id()));
        match DirBuilder::new().mode(DIR_MODE).create(&path) {
            Ok(()) => return Ok(path),
            // A leftover of an earlier process that had the same id: try the next name.
            Err(error)
                if error.kind() == io::ErrorKind::AlreadyExists
                    && attempts + 1 < CLAIM_ATTEMPTS =>
            {
                attempts += 1;
            }
            Err(error) => return Err(io_error(&path)(error)),
        }
    }
}

/// A package ready for [`Store::publish`]: written to a temporary directory, or already in the
/// store. Dropping it unpublished removes the directory.
#[derive(Debug)]
pub struct Staged {
    digest: Digest,
    files: Files,
}

/// Where the files of a [`Staged`] package are.
#[derive(Debug)]
enum Files {
    /// In a temporary directory of the stage's own.
    Written(StagedDir),
    /// In the store, which had the digest when the package was staged; the package is kept to be
    /// written if the store loses it before the publish.
    Held {
        package: Box<Package>,
        stored: StoredPackage,
    },
}

/// The temporary directory a package is staged in, removed when it is dropped.
#[derive(Debug)]
struct StagedDir {
    dir: PathBuf,
}

impl Staged {
    /// The staged files as a package, readable until they are published or dropped, or, for a
    /// package the store had already, until it is removed from the store.
    #[must_use]
    pub fn package(&self) -> StoredPackage {
        match &self.files {
            Files::Written(staged) => StoredPackage {
                digest: self.digest,
                dir: staged.dir.clone(),
            },
            Files::Held { stored, .. } => stored.clone(),
        }
    }

    /// The digest the package is published under.
    pub fn digest(&self) -> &Digest {
        &self.digest
    }
}

impl Drop for StagedDir {
    fn drop(&mut self) {
        // Best effort: a leftover in `tmp/` is harmless. After a publish the directory has been
        // renamed into the store, and its temporary name, unique to this process, is not reused,
        // so the removal finds nothing.
        let _ = remove_tree(&self.dir);
    }
}

/// A package in the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredPackage {
    digest: Digest,
    dir: PathBuf,
}

impl StoredPackage {
    /// The digest the package is stored under.
    pub fn digest(&self) -> &Digest {
        &self.digest
    }

    /// The package's read-only directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Whether the package has instructions, the regular file `instructions.md`; like
    /// [`StoredPackage::manifest`], without checking the content against the digest.
    pub fn has_instructions(&self) -> bool {
        fs::symlink_metadata(self.dir.join(INSTRUCTIONS)).is_ok_and(|metadata| metadata.is_file())
    }

    /// Reads and parses the manifest, `agent.json`, and gives each bundled server its method from
    /// its `mcp/<name>/manifest.json`.
    ///
    /// Unlike [`StoredPackage::read`], this does not check the content against the digest, nor a
    /// bundled server's files: it serves listings, readiness, and the labels of results (a name
    /// and version for a title), which show what a package says of itself and would otherwise
    /// read it whole. Whatever uses the package itself (running, inspecting, saving) reads it with
    /// [`StoredPackage::read`] or [`StoredPackage::artifact`]. Each file is at most
    /// [`MAX_JSON_BYTES`], all of them together at most [`MAX_BYTES`], the bound of a whole
    /// package, and so is what the bundled servers' manifests keep in memory, as
    /// [`Package::from_tree`] counts it.
    ///
    /// # Errors
    ///
    /// [`StoreError::Corrupt`] when `agent.json` or a bundled server's `manifest.json` is missing,
    /// not a regular file, or invalid, or the files are over their bounds, and [`StoreError::Io`]
    /// when reading fails.
    pub fn manifest(&self) -> Result<Manifest, StoreError> {
        let mut budget = MAX_BYTES;
        let mut kept = 0u64;
        let bytes = self.read_json(MANIFEST_FILE, &mut budget)?;
        let mut manifest = Manifest::from_bytes(&bytes)
            .map_err(|error| self.corrupt(format!("{MANIFEST_FILE} is invalid: {error}")))?;
        for (name, server) in &mut manifest.mcp_servers {
            if server.bundle.is_none() {
                continue;
            }
            let path = format!("mcp/{name}/{}", bundle::MANIFEST);
            let bytes = self.read_json(&path, &mut budget)?;
            let read = bundle::parse(&bytes)
                .map_err(|error| self.corrupt(format!("{path} is invalid: {error}")))?;
            kept = kept.saturating_add(read.kept_bytes());
            if kept > MAX_BYTES {
                return Err(
                    self.corrupt(PackageError::BundlesTooLarge { max: MAX_BYTES }.to_string())
                );
            }
            server.attach_bundle(read);
        }
        Ok(manifest)
    }

    /// Reads the JSON file at `path` below the package, at most [`MAX_JSON_BYTES`] and at most
    /// `budget`, which it charges with what it read.
    fn read_json(&self, path: &str, budget: &mut u64) -> Result<Vec<u8>, StoreError> {
        let full = self.dir.join(path);
        // A file an agent planted in its place, a FIFO or a link, is neither followed nor waited
        // on, which prune would do under the store-wide lock.
        let file = match pandra_fs::open_regular(&full, OpenMode::Read)? {
            Opened::File(file) => file,
            Opened::Missing => return Err(self.corrupt(format!("{path} is missing"))),
            Opened::NotRegular => {
                return Err(self.corrupt(format!("{path} is not a regular file")));
            }
        };
        // One byte more than a JSON file may have, so that a larger file is reported as such.
        let max = u64::try_from(MAX_JSON_BYTES).map_or(u64::MAX, |max| max.saturating_add(1));
        let limit = max.min(budget.saturating_add(1));
        let mut bytes = Vec::new();
        file.take(limit)
            .read_to_end(&mut bytes)
            .map_err(io_error(&full))?;
        let read = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if read > *budget {
            return Err(self.corrupt(format!(
                "its manifests hold more than the {MAX_BYTES} bytes of a package"
            )));
        }
        *budget -= read;
        Ok(bytes)
    }

    /// Reads the package, checking that it is valid and that its digest is the one it is stored
    /// under.
    ///
    /// # Errors
    ///
    /// [`StoreError::Corrupt`] when the directory is not a valid package or its digest differs,
    /// and [`StoreError::Io`] when reading fails.
    pub fn read(&self) -> Result<Package, StoreError> {
        self.load().map(|(package, _)| package)
    }

    /// Reads the package as its OCI artifact, with the checks of [`StoredPackage::read`].
    ///
    /// # Errors
    ///
    /// As [`StoredPackage::read`].
    pub fn artifact(&self) -> Result<OciArtifact, StoreError> {
        self.load().map(|(_, artifact)| artifact)
    }

    fn load(&self) -> Result<(Package, OciArtifact), StoreError> {
        let tree =
            Tree::from_directory(&self.dir, &Limits::default()).map_err(|error| match error {
                TreeError::Io { path, source } => StoreError::Io { path, source },
                other => self.corrupt(other.to_string()),
            })?;
        let package = Package::from_tree(tree).map_err(|error| self.corrupt(error.to_string()))?;
        let artifact = package.to_oci();
        let digest = artifact.digest();
        if digest != self.digest {
            return Err(self.corrupt(format!("its content has the digest {digest}")));
        }
        Ok((package, artifact))
    }

    fn corrupt(&self, reason: String) -> StoreError {
        StoreError::Corrupt {
            digest: self.digest,
            reason,
        }
    }
}

/// A package renamed out of the store whose files are not deleted yet.
#[derive(Debug)]
#[must_use = "the files stay in the temporary directory until `finish` deletes them"]
pub struct PendingRemoval {
    package: StoredPackage,
}

impl PendingRemoval {
    /// The package, readable until `finish` deletes it.
    pub fn package(&self) -> &StoredPackage {
        &self.package
    }

    /// Where the package's files wait to be deleted.
    pub fn dir(&self) -> &Path {
        self.package.dir()
    }

    /// Deletes the package's files. Call it after releasing the store-wide lock: nothing in the
    /// store refers to them any more, and deleting a large package takes time.
    ///
    /// # Errors
    ///
    /// [`StoreError::Io`] when something cannot be deleted; what is left in `tmp/` is harmless.
    pub fn finish(self) -> Result<(), StoreError> {
        let dir = self.package.dir();
        remove_tree(dir).map_err(io_error(dir))
    }
}

/// Writes `tree` into the existing, empty directory `dir`, in [`Tree::iter`] order, which puts
/// every directory before its entries.
///
/// Every directory is created with `create_dir` and every file with `create_new`, so nothing
/// that exists is merged into or replaced: two names that the package keeps apart but the file
/// system treats as one (case folding, normalization, ignorable characters, short names) fail
/// here instead of becoming one entry. Files get 0444, or 0555 when executable, and directories
/// 0555 once their entries exist; the mode of `dir` is the caller's. With
/// [`Durability::Synced`], every file and subdirectory is flushed with
/// [`pandra_fs::sync_before_barrier`] and `dir` ends with [`File::sync_all`](fs::File::sync_all),
/// so the whole tree survives a crash once this returns without paying a device cache flush
/// (`F_FULLFSYNC` on macOS) per entry.
///
/// # Errors
///
/// [`StoreError`] when an entry cannot be created or written, or already exists.
pub(crate) fn write_tree(
    dir: &Path,
    tree: &Tree,
    durability: Durability,
) -> Result<(), StoreError> {
    let unpack = |path: &Path| {
        let path = path.to_path_buf();
        move |source| StoreError::Unpack { path, source }
    };
    let mut directories = Vec::new();
    for (path, node) in tree.iter() {
        let target = dir.join(path.as_str());
        match node {
            Node::Directory => {
                DirBuilder::new()
                    .mode(DIR_MODE)
                    .create(&target)
                    .map_err(unpack(&target))?;
                directories.push(target);
            }
            Node::File(file) => {
                create_file(&target, file, durability).map_err(unpack(&target))?;
            }
        }
    }
    for directory in &directories {
        set_mode(directory, READ_ONLY_DIR_MODE).map_err(unpack(directory))?;
        if durability == Durability::Synced {
            sync_dir_before_barrier(directory).map_err(unpack(directory))?;
        }
    }
    if durability == Durability::Synced {
        sync_dir(dir).map_err(unpack(dir))?;
    }
    Ok(())
}

/// Whether [`write_tree`] syncs what it writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Durability {
    /// Every file and directory is flushed and `dir` ends with a full sync barrier, as a
    /// directory that is published by a rename must be.
    Synced,
    /// Nothing is synced: a scratch directory that its caller reads and removes, and that
    /// `system prune` collects after a crash. Syncing writes every file out to the disk before
    /// this returns and ends with a flush of the disk's cache, which such a directory does not
    /// need.
    Unsynced,
}

/// Creates the file at `path` with the contents and mode of `file`, failing if anything exists
/// there, and flushes it for the caller's barrier when `durability` says so.
///
/// A failed write leaves the file for the caller, which removes the whole staging directory.
fn create_file(path: &Path, file: &pandra_package::File, durability: Durability) -> io::Result<()> {
    let mode = match file.mode() {
        FileMode::Regular => FILE_MODE,
        FileMode::Executable => EXECUTABLE_MODE,
    };
    let mut handle = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)?;
    handle.write_all(file.contents())?;
    // The process's umask may have removed bits when the file was created.
    handle.set_permissions(Permissions::from_mode(mode))?;
    if durability == Durability::Synced {
        pandra_fs::sync_before_barrier(&handle)?;
    }
    Ok(())
}

/// Deletes the directory `root` and everything in it, first giving every directory the owner's
/// permissions back so its entries can be deleted. Links are never followed.
fn remove_tree(root: &Path) -> io::Result<()> {
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        set_mode(&dir, DIR_MODE)?;
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            // `file_type` does not follow links.
            if entry.file_type()?.is_dir() {
                pending.push(entry.path());
            }
        }
    }
    fs::remove_dir_all(root)
}

pub(crate) fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    fs::set_permissions(path, Permissions::from_mode(mode))
}

fn sync_dir_before_barrier(dir: &Path) -> io::Result<()> {
    let handle = fs::File::open(dir)?;
    pandra_fs::sync_before_barrier(&handle)
}

pub(crate) fn sync_dir(dir: &Path) -> io::Result<()> {
    fs::File::open(dir).and_then(|handle| handle.sync_all())
}

#[cfg(test)]
mod tests {
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    use pandra_fs::EnvVars;
    use pandra_package::{PackagePath, to_canonical_vec};
    use pandra_test_support::TempDir;
    use serde_json::json;

    use super::*;

    fn entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .expect("list")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .into_string()
                    .expect("UTF-8")
            })
            .collect();
        names.sort();
        names
    }

    /// Takes the store-wide lock, which nothing else holds in a test's own data directory.
    fn lock(locks: &LockDir) -> StoreLock<'_> {
        let future = pin!(locks.store(|| panic!("nothing else holds the lock")));
        match future.poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(lock) => lock.expect("lock"),
            Poll::Pending => panic!("the lock is free, so it is taken at once"),
        }
    }

    fn tree(files: &[(&str, &[u8])]) -> Tree {
        let mut tree = Tree::new();
        for (path, contents) in files {
            tree.insert_file(
                PackagePath::try_new(path).expect("path"),
                contents.to_vec(),
                FileMode::Regular,
            )
            .expect("insert");
        }
        tree
    }

    #[test]
    fn write_tree_never_merges() {
        let tree = tree(&[("agent.json", b"new"), ("skills/x/a.md", b"new")]);
        // (an entry that exists already, where writing stops)
        for (planted, stops_at) in [("agent.json", "agent.json"), ("skills/x/a.md", "skills")] {
            let dir = TempDir::new();
            let planted = dir.path().join(planted);
            fs::create_dir_all(planted.parent().expect("parent")).expect("create parents");
            fs::write(&planted, "planted").expect("plant");

            let error =
                write_tree(dir.path(), &tree, Durability::Synced).expect_err("an entry exists");
            assert!(
                matches!(
                    &error,
                    StoreError::Unpack { path, source }
                        if *path == dir.path().join(stops_at)
                            && source.kind() == io::ErrorKind::AlreadyExists
                ),
                "{error:?}"
            );
            assert_eq!(fs::read(&planted).expect("read"), b"planted");
        }
    }

    #[test]
    fn delete_renames_before_removing() {
        let home = TempDir::new();
        let env = EnvVars::from_vars([("HOME".into(), home.path().into())]);
        let dirs = Dirs::from_env(&env).expect("dirs");
        let store = Store::open(&dirs).expect("open");
        let manifest = to_canonical_vec(&json!({
            "$schema": "https://pandra.io/schemas/agent-package/0.1.0.schema.json",
            "name": "reviewer",
        }))
        .expect("manifest");
        let package = Package::from_tree(tree(&[("agent.json", &manifest)])).expect("package");
        let staged = store.stage(&package).expect("stage");
        let locks = store.lock_dir().expect("lock directory");
        let lock = lock(&locks);
        let digest = store.publish(&lock, staged).expect("publish").digest;

        let pending = store.delete_package(&lock, &digest).expect("delete");
        assert_eq!(store.package(&digest).expect("look up"), None);
        let tmp = dirs.data_dir().join("tmp");
        let waiting = entries(&tmp);
        assert!(
            matches!(waiting.as_slice(), [name] if name.starts_with("remove-")),
            "{waiting:?}"
        );

        drop(lock);
        pending.finish().expect("finish");
        assert_eq!(entries(&tmp), Vec::<String>::new());
    }
}
