//! The VM backend's parts under the data directory: kernels and RAM disks by pin, unpacked images
//! by manifest digest and writer version, and disks by ID with the disk's policy beside each.
//!
//! Each part is built in a directory of `tmp/` and published by one rename, so it is complete or
//! absent; a removal renames it into `tmp/` first, as a harness home's does. Only host processes
//! write here, and no share with a guest reaches `vm/` or `tmp/`, so records are read with
//! [`read_regular_record`] and nothing else of who wrote them is checked.

mod assets;
mod disks;
mod images;

pub(crate) use assets::kernel_name;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::{fmt, fs, io};

use pandra_fs::{Dirs, StoreLock, remove_tree};
use pandra_package::Digest;
use pandra_protocol::NetworkPreset;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::StoreError;
use crate::layout::Layout;
use crate::record::read_regular_record;
use crate::sessions::workspace::{PendingDelete, take_out};
use crate::store::{claim_temporary, sync_dir};

/// How many hexadecimal digits a disk's ID has: 16 random bytes, as a session's ID.
const DISK_ID_DIGITS: usize = 32;

/// The file of an unpacked image's facts.
const FACTS_FILE: &str = "image.json";

/// A disk's identifier: 32 lowercase hexadecimal digits, as a session's; anything else is
/// refused, so the text is safe as a directory name.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct DiskId(String);

impl DiskId {
    /// The 32 hexadecimal digits.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DiskId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for DiskId {
    type Err = ParseDiskIdError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if pandra_package::is_lower_hex(text, DISK_ID_DIGITS) {
            Ok(Self(text.to_owned()))
        } else {
            Err(ParseDiskIdError)
        }
    }
}

impl TryFrom<String> for DiskId {
    type Error = ParseDiskIdError;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl From<DiskId> for String {
    fn from(id: DiskId) -> Self {
        id.0
    }
}

/// A text is not a disk's ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("a disk's ID is 32 lowercase hexadecimal digits")]
pub struct ParseDiskIdError;

/// What an image's configuration said, kept so that a start needs no registry: `image.json`, a
/// versioned record. The label is checked before an image is unpacked, and nothing reads the
/// `diff_ids` afterwards.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageFacts {
    /// The image's environment variables, in its order.
    pub env: Vec<(String, String)>,
}

/// An image unpacked into a root disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnpackedImage {
    /// The digest of the platform manifest it was unpacked from.
    pub manifest: Digest,
    /// Its directory.
    pub dir: PathBuf,
    /// What its configuration said.
    pub facts: ImageFacts,
}

impl UnpackedImage {
    /// The root disk, which a session's disk is cloned from.
    pub fn disk(&self) -> PathBuf {
        self.dir.join(images::DISK_FILE)
    }
}

/// A VM store operation failed.
#[derive(Debug, Error)]
pub enum VmStoreError {
    /// The data directory's volume cannot clone a file, and a disk is never copied whole.
    #[error("the volume cannot clone files")]
    CloneUnsupported {
        /// The data directory.
        path: PathBuf,
    },
    /// Reading or writing the data directory failed.
    #[error("cannot use the data directory")]
    Io {
        /// The path the operation was on.
        path: PathBuf,
        /// The operating system's error.
        #[source]
        source: io::Error,
    },
    /// A record cannot be read or written, such as `image.json` or a reference record.
    #[error(transparent)]
    Record(#[from] StoreError),
}

/// Wraps an operating system error on `path` in [`VmStoreError::Io`].
fn io_error(path: &Path) -> impl FnOnce(io::Error) -> VmStoreError {
    let path = path.to_path_buf();
    move |source| VmStoreError::Io { path, source }
}

/// The kinds of parts, each with its directory's files and the prefix of its names in `tmp/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Kernel,
    Guest,
    Image,
    Disk,
}

impl Kind {
    /// The word in its names in `tmp/`: `vm-<word>-*` while staged, `vm-<word>-remove-*` while
    /// removed.
    fn word(self) -> &'static str {
        match self {
            Self::Kernel => "kernel",
            Self::Guest => "guest",
            Self::Image => "image",
            Self::Disk => "disk",
        }
    }

    /// The files a complete part of this kind has.
    fn files(self) -> &'static [&'static str] {
        match self {
            Self::Kernel => &[assets::KERNEL_FILE],
            Self::Guest => &[assets::INITRD_FILE],
            Self::Image => &[images::DISK_FILE, FACTS_FILE],
            Self::Disk => &[images::DISK_FILE],
        }
    }

    /// Whether `dir` holds a complete part of this kind: each of its files is a regular file, and
    /// an image's facts can be read.
    fn is_complete(self, dir: &Path) -> bool {
        let files = self.files().iter().all(|file| is_regular(&dir.join(file)));
        files
            && (self != Self::Image
                || matches!(
                    read_regular_record::<ImageFacts>(&dir.join(FACTS_FILE)),
                    Ok(Some(_))
                ))
    }

    /// The directory that holds the parts of this kind.
    fn parent(self, layout: &Layout) -> PathBuf {
        match self {
            Self::Kernel => layout.vm_kernels(),
            Self::Guest => layout.vm_guests(),
            Self::Image => layout.vm_images(),
            Self::Disk => layout.vm_disks(),
        }
    }

    fn remove_prefix(self) -> String {
        format!("vm-{}-remove", self.word())
    }
}

/// `path` when it is a regular file, not followed through a link; `None` when nothing or
/// something else is there.
///
/// # Errors
///
/// [`VmStoreError::Io`] when whether it is there cannot be read.
fn regular_file(path: PathBuf) -> Result<Option<PathBuf>, VmStoreError> {
    match fs::symlink_metadata(&path) {
        Ok(metadata) => Ok(metadata.is_file().then_some(path)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io_error(&path)(error)),
    }
}

/// Whether `path` is a regular file, not followed through a link.
fn is_regular(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file())
}

/// A directory under `tmp/` that becomes a stored part when published, and is removed with what
/// it holds when dropped otherwise.
#[derive(Debug)]
pub struct StagedPart {
    dir: PathBuf,
    parent: PathBuf,
    destination: PathBuf,
    kind: Kind,
    tmp: PathBuf,
}

impl StagedPart {
    /// The staging directory, where the caller writes the part's files.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// One rename into place; when a complete part is there already, it is kept and the staging
    /// removed. Returns the part's directory.
    ///
    /// # Errors
    ///
    /// [`VmStoreError::Io`] when the parent cannot be created or the rename fails, and
    /// [`VmStoreError::Record`] when an incomplete part in the way cannot be taken out.
    pub fn publish(self) -> Result<PathBuf, VmStoreError> {
        let destination = self.destination.clone();
        if self.kind.is_complete(&destination) {
            // Another process published the same part: it is kept, and this copy goes.
            return Ok(destination);
        }
        let parent = &self.parent;
        pandra_fs::create_private_dirs(parent).map_err(io_error(parent))?;
        if let Some(incomplete) = take_out(&destination, &self.tmp, &self.kind.remove_prefix())? {
            // Best effort: what is left in `tmp/` is harmless and pruned.
            let _ = incomplete.finish();
        }
        match fs::rename(&self.dir, &destination) {
            Ok(()) => {}
            // Another process renamed its copy into place between the check and the rename.
            Err(_) if self.kind.is_complete(&destination) => return Ok(destination),
            Err(error) => return Err(io_error(&destination)(error)),
        }
        sync_dir(parent).map_err(io_error(parent))?;
        Ok(destination)
    }
}

impl Drop for StagedPart {
    fn drop(&mut self) {
        // Best effort: a leftover in `tmp/` is harmless. After a publish the directory has been
        // renamed into place, and its temporary name, unique to this process, is not reused, so
        // the removal finds nothing.
        let _ = remove_tree(&self.dir);
    }
}

/// A stored part, as prune lists and removes them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoredPart {
    /// A session's disk, with its policy.
    Disk(DiskId),
    /// An unpacked image.
    Image {
        /// The digest of its platform manifest.
        manifest: Digest,
        /// The writer version that unpacked it.
        writer: u32,
    },
    /// A kernel: its directory's name, the version and 12 digits of the manifest digest.
    Kernel(String),
    /// A guest's RAM disk: its directory's name, the key's hexadecimal digits.
    Guest(String),
}

/// The reference record of an unpacked image: the reference a run named and the platform
/// manifest it resolved to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageReference {
    /// The reference's text.
    pub reference: String,
    /// The digest of the platform manifest.
    pub manifest: Digest,
}

/// What was approved for a disk's VM while its sessions ran: `policy.json` beside the disk, a
/// versioned record, always written whole.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DiskPolicy {
    /// The approved destinations, as `host:port` in a destination's display form; the crate that
    /// writes them parses and bounds them.
    pub allowed_hosts: BTreeSet<String>,
    /// The preset set with `pandra policy network-preset`, which a resume reads between the
    /// configuration's and `--network-preset`.
    pub network: Option<NetworkPreset>,
}

/// What reads a part from its directory's name.
type ParseName = fn(&str) -> Option<StoredPart>;

/// The VM backend's parts in one data directory.
#[derive(Debug)]
pub struct VmStore {
    layout: Layout,
    writer: u32,
}

impl VmStore {
    /// The store in the data directory of `dirs`, whose images are those `writer_version`
    /// unpacked; nothing is created until a part is.
    pub fn new(dirs: &Dirs, writer_version: u32) -> VmStore {
        Self {
            layout: Layout::new(dirs.data_dir()),
            writer: writer_version,
        }
    }

    /// Claims a staging directory for a part of `kind` that goes to `destination`.
    fn stage(&self, kind: Kind, destination: PathBuf) -> Result<StagedPart, VmStoreError> {
        let tmp = self.tmp()?;
        let dir = claim_temporary(&tmp, &format!("vm-{}", kind.word()))?;
        Ok(StagedPart {
            dir,
            parent: kind.parent(&self.layout),
            destination,
            kind,
            tmp,
        })
    }

    /// The data directory's `tmp/`, created when missing.
    fn tmp(&self) -> Result<PathBuf, VmStoreError> {
        let tmp = self.layout.tmp();
        pandra_fs::create_private_dirs(&tmp).map_err(io_error(&tmp))?;
        Ok(tmp)
    }

    /// Every entry of `vm/disks`, `vm/images`, `vm/kernel`, and `vm/guest` whose name parses as
    /// a part of its directory, each kind in the order of its names.
    ///
    /// # Errors
    ///
    /// [`VmStoreError::Io`] when a directory cannot be listed.
    pub fn parts(&self) -> Result<Vec<StoredPart>, VmStoreError> {
        let mut parts = Vec::new();
        let listings: [(PathBuf, ParseName); 4] = [
            (self.layout.vm_disks(), |name| {
                name.parse().ok().map(StoredPart::Disk)
            }),
            (self.layout.vm_images(), images::parse_name),
            (self.layout.vm_kernels(), |name| {
                assets::is_kernel_name(name).then(|| StoredPart::Kernel(name.to_owned()))
            }),
            (self.layout.vm_guests(), |name| {
                pandra_package::is_lower_hex(name, 64).then(|| StoredPart::Guest(name.to_owned()))
            }),
        ];
        for (dir, parse) in listings {
            let mut names =
                crate::entries(&dir, |name| Some(name.to_owned())).map_err(io_error(&dir))?;
            names.sort_unstable();
            parts.extend(names.iter().filter_map(|name| parse(name)));
        }
        Ok(parts)
    }

    /// The directory of `part` and its kind.
    fn part_dir(&self, part: &StoredPart) -> (Kind, PathBuf) {
        match part {
            StoredPart::Disk(id) => (Kind::Disk, self.layout.vm_disk(id)),
            StoredPart::Image { manifest, writer } => {
                (Kind::Image, self.layout.vm_image(manifest, *writer))
            }
            StoredPart::Kernel(name) => (Kind::Kernel, self.layout.vm_kernels().join(name)),
            StoredPart::Guest(name) => (Kind::Guest, self.layout.vm_guests().join(name)),
        }
    }

    /// The directory of `part`, whose age prune reads.
    pub fn dir(&self, part: &StoredPart) -> PathBuf {
        self.part_dir(part).1
    }

    /// Renames `part` into `tmp/vm-<kind>-remove-*`, so it is gone at once, and returns what
    /// deletes it after the store-wide lock is released; `None` when it is gone already.
    ///
    /// # Errors
    ///
    /// [`VmStoreError::Record`] with [`StoreError::Io`] when it cannot be moved.
    pub fn take(
        &self,
        _lock: &StoreLock<'_>,
        part: &StoredPart,
    ) -> Result<Option<PendingDelete>, VmStoreError> {
        let (kind, dir) = self.part_dir(part);
        self.take_dir(kind, &dir)
    }

    fn take_dir(&self, kind: Kind, dir: &Path) -> Result<Option<PendingDelete>, VmStoreError> {
        let tmp = self.tmp()?;
        Ok(take_out(dir, &tmp, &kind.remove_prefix())?)
    }
}
