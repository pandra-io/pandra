//! The store of managed harnesses: `<data>/harnesses/<name>/<version>/` for the host's builds and
//! `<data>/harnesses/<name>/<version>-<platform>/` for another platform's, each holding its entry
//! file, built in a private staging directory under `<data>/tmp/` and moved into place with
//! one rename.
//!
//! What is on disk decides which program runs, and another process or the user may change it, so
//! nothing here trusts a directory that lacks its entry file or whose name is not a release.

use std::fs::{self, DirBuilder};
use std::io::{self, ErrorKind};
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};

use pandra_fs::{Dirs, FsError, random_bytes, remove_tree, to_hex};
use pandra_protocol::HarnessKind;

use super::{Platform, ReleaseVersion, release_version};

/// The mode of every directory the store creates: the user's only.
const DIR_MODE: u32 = 0o700;

/// A managed harness: a version directory whose entry file exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedHarness {
    /// The harness.
    pub harness: HarnessKind,
    /// The version, from the directory's name.
    pub version: ReleaseVersion,
    /// The version directory.
    pub dir: PathBuf,
    /// The entry file, the program a run starts.
    pub entry: PathBuf,
}

/// The store of managed harnesses under `<data>/harnesses/`. `entry` arguments are the
/// adapter's program name (`claude`), which is also the build's entry file.
#[derive(Debug)]
pub struct ManagedHarnesses {
    data_dir: PathBuf,
}

impl ManagedHarnesses {
    /// The named lock every install and `pandra harness remove` take.
    pub const LOCK_NAME: &'static str = "harness-install";

    /// The store of the data directory; does no I/O.
    pub fn new(dirs: &Dirs) -> ManagedHarnesses {
        ManagedHarnesses {
            data_dir: dirs.data_dir().to_path_buf(),
        }
    }

    /// The directory of one version: `<data>/harnesses/<name>/<version>` for the host's build
    /// (`platform` `None`), `<version>-<platform>` for another platform's.
    pub fn dir(
        &self,
        harness: HarnessKind,
        version: &ReleaseVersion,
        platform: Option<Platform>,
    ) -> PathBuf {
        self.harness_dir(harness).join(dir_name(version, platform))
    }

    /// The installation of `version`, when its directory and the store's directories above it
    /// are real directories and it holds `entry` as a regular file. An agent can write the data
    /// directory, so a link at any of them is refused rather than followed to a program it chose.
    pub fn installed(
        &self,
        harness: HarnessKind,
        version: &ReleaseVersion,
        entry: &str,
        platform: Option<Platform>,
    ) -> Option<ManagedHarness> {
        let dir = self.dir(harness, version, platform);
        let entry = dir.join(entry);
        let is_file =
            fs::symlink_metadata(&entry).is_ok_and(|metadata| metadata.file_type().is_file());
        (self.store_dirs(harness).iter().all(|dir| is_own_dir(dir)) && is_own_dir(&dir) && is_file)
            .then(|| ManagedHarness {
                harness,
                version: version.clone(),
                dir,
                entry,
            })
    }

    /// Every installation of `harness` for `platform`, in no order: the directories named
    /// `X.Y.Z` (`X.Y.Z-<platform>` for another platform's) that hold their entry file. Other
    /// names are ignored.
    ///
    /// # Errors
    ///
    /// [`FsError::Io`] when the harness's directory exists and cannot be read.
    pub fn list(
        &self,
        harness: HarnessKind,
        entry: &str,
        platform: Option<Platform>,
    ) -> Result<Vec<ManagedHarness>, FsError> {
        let suffix = platform.map(|platform| format!("-{}", platform_name(platform)));
        let dir = self.harness_dir(harness);
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => return Err(io("read the directory", &dir, source)),
        };
        let mut found = Vec::new();
        for item in entries {
            let item = item.map_err(|source| io("read the directory", &dir, source))?;
            let Some(version) = item
                .file_name()
                .to_str()
                .and_then(|name| match &suffix {
                    None => Some(name),
                    Some(suffix) => name.strip_suffix(suffix.as_str()),
                })
                .and_then(|name| release_version(name).ok())
            else {
                continue;
            };
            found.extend(self.installed(harness, &version, entry, platform));
        }
        Ok(found)
    }

    /// Creates the staging directory of an install of `version`, after removing the leftover
    /// staging directories of `harness`, which an interrupted install leaves.
    ///
    /// Callers hold [`Self::LOCK_NAME`], so no other install is using a leftover.
    ///
    /// # Errors
    ///
    /// [`FsError::Io`] when a directory cannot be created or a leftover removed.
    pub fn stage(
        &self,
        harness: HarnessKind,
        version: &ReleaseVersion,
        platform: Option<Platform>,
    ) -> Result<Staging, FsError> {
        let name = dir_name(version, platform);
        let tmp = self.data_dir.join("tmp");
        own_dirs(&[&tmp])?;
        create_dirs(&tmp)?;
        // The prefix also matches a leftover download beside a staging directory.
        let prefix = format!("harness-{}-", harness.as_str());
        let items = fs::read_dir(&tmp).map_err(|source| io("read the directory", &tmp, source))?;
        for item in items {
            let item = item.map_err(|source| io("read the directory", &tmp, source))?;
            if !item.file_name().to_string_lossy().starts_with(&prefix) {
                continue;
            }
            // A file of that name would otherwise block every later install.
            remove_any(&item.path())?;
        }
        let suffix = to_hex(&random_bytes::<4>()?);
        let dir = tmp.join(format!("{prefix}{name}-{suffix}"));
        DirBuilder::new()
            .mode(DIR_MODE)
            .create(&dir)
            .map_err(|source| io("create the directory", &dir, source))?;
        Ok(Staging {
            dir,
            name,
            harness,
            version: version.clone(),
            store_dirs: self.store_dirs(harness),
        })
    }

    /// Deletes the directory of `version` for `platform`; `false` when it did not exist.
    ///
    /// # Errors
    ///
    /// [`FsError::Io`] when it exists and cannot be removed.
    pub fn remove(
        &self,
        harness: HarnessKind,
        version: &ReleaseVersion,
        platform: Option<Platform>,
    ) -> Result<bool, FsError> {
        own_dirs(&self.store_dirs(harness))?;
        remove_any(&self.dir(harness, version, platform))
    }

    fn harness_dir(&self, harness: HarnessKind) -> PathBuf {
        self.data_dir.join("harnesses").join(harness.as_str())
    }

    /// `<data>/harnesses` and `<data>/harnesses/<name>`, which every change goes through.
    fn store_dirs(&self, harness: HarnessKind) -> [PathBuf; 2] {
        [self.data_dir.join("harnesses"), self.harness_dir(harness)]
    }
}

/// A directory under `<data>/tmp/` that becomes the installation when completed, and is removed
/// with what it holds when dropped otherwise.
#[derive(Debug)]
pub struct Staging {
    dir: PathBuf,
    /// The name of the installation's directory.
    name: String,
    harness: HarnessKind,
    version: ReleaseVersion,
    /// `<data>/harnesses` and the harness's directory in it.
    store_dirs: [PathBuf; 2],
}

impl Staging {
    /// The staging directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Where a package is downloaded before it is unpacked into [`Self::dir`]: a file beside the
    /// directory, removed with it, so no archive ends up in the installation.
    pub fn download_path(&self) -> PathBuf {
        let mut name = self.dir.as_os_str().to_owned();
        name.push(".download");
        PathBuf::from(name)
    }

    /// Moves the staging directory into place with one rename, replacing whatever is at the
    /// destination. Callers hold [`ManagedHarnesses::LOCK_NAME`] and checked `installed`
    /// after taking it, so the destination is never a complete installation here, and they
    /// wrote and checked `entry` before.
    ///
    /// # Errors
    ///
    /// [`FsError::Io`] when the destination cannot be cleared or the rename fails; the
    /// staging directory is removed then.
    pub fn complete(self, entry: &str) -> Result<ManagedHarness, FsError> {
        let [_, harness_dir] = &self.store_dirs;
        own_dirs(&self.store_dirs)?;
        create_dirs(harness_dir)?;
        let dest = harness_dir.join(&self.name);
        remove_any(&dest)?;
        fs::rename(&self.dir, &dest)
            .map_err(|source| io("move the installation into place from", &self.dir, source))?;
        Ok(ManagedHarness {
            harness: self.harness,
            version: self.version.clone(),
            entry: dest.join(entry),
            dir: dest,
        })
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        // After `complete` the directory is gone and this finds nothing; otherwise it removes a
        // partial or refused download with it. A leftover is reclaimed by the next `stage`.
        let _ = remove_tree(&self.dir);
        let _ = remove_any(&self.download_path());
    }
}

/// The name of the directory of `version` for `platform`: the version for the host's build, and
/// `<version>-<platform>` for another platform's, so the store never asks which platform the host
/// is.
fn dir_name(version: &ReleaseVersion, platform: Option<Platform>) -> String {
    match platform {
        None => version.as_str().to_owned(),
        Some(platform) => format!("{}-{}", version.as_str(), platform_name(platform)),
    }
}

/// The name of a platform the store keeps.
///
/// # Panics
///
/// For a platform without a name, which no caller passes.
fn platform_name(platform: Platform) -> &'static str {
    platform
        .name()
        .expect("a platform the store keeps has a name")
}

/// The error of a file system operation on `path`.
fn io(operation: &'static str, path: &Path, source: io::Error) -> FsError {
    FsError::Io {
        operation,
        path: path.to_path_buf(),
        source,
    }
}

/// Removes whatever is at `path` without following a link: a directory tree, or a file or link
/// that a stray tool left where a directory belongs; `false` when nothing was there.
fn remove_any(path: &Path) -> Result<bool, FsError> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(source) => Err(io("inspect", path, source)),
        Ok(metadata) if metadata.is_dir() => remove_tree(path).map(|()| true),
        Ok(_) => fs::remove_file(path)
            .map(|()| true)
            .map_err(|source| io("remove the file", path, source)),
    }
}

/// Whether `path` is a directory itself, not a link to one.
fn is_own_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

/// Refuses before any change when one of `dirs` exists and is not a directory itself: an agent
/// that can write the data directory could plant a link there to send a removal elsewhere.
fn own_dirs<P: AsRef<Path>>(dirs: &[P]) -> Result<(), FsError> {
    for dir in dirs {
        let dir = dir.as_ref();
        match fs::symlink_metadata(dir) {
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                return Err(io(
                    "use the directory",
                    dir,
                    io::Error::other("it is a link or a file, not a directory"),
                ));
            }
            Err(source) => return Err(io("inspect", dir, source)),
        }
    }
    Ok(())
}

/// Creates `dir` and its missing parents, each the user's only.
fn create_dirs(dir: &Path) -> Result<(), FsError> {
    pandra_fs::create_private_dirs(dir).map_err(|source| io("create the directory", dir, source))
}
