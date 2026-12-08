//! Session disks, each a clone of an unpacked image, with the disk's policy beside it.

use std::fs;
use std::path::{Path, PathBuf};

use pandra_fs::{random_bytes, remove_tree, to_hex};

use super::images::DISK_FILE;
use super::{
    DiskId, DiskPolicy, Kind, UnpackedImage, VmStore, VmStoreError, io_error, regular_file,
};
use crate::record::{read_regular_record, write_record};
use crate::store::{claim_temporary, sync_dir};

/// The disk's policy beside its `disk.img`.
const POLICY_FILE: &str = "policy.json";

impl VmStore {
    /// The disk `disk`, when it is there.
    ///
    /// # Errors
    ///
    /// [`VmStoreError::Io`] when whether it is there cannot be read.
    pub fn disk(&self, disk: &DiskId) -> Result<Option<PathBuf>, VmStoreError> {
        regular_file(self.layout.vm_disk(disk).join(DISK_FILE))
    }

    /// Creates a disk, a clone of `image`'s root disk, and returns its new ID, which the caller
    /// names in a session's record at once.
    ///
    /// # Errors
    ///
    /// [`VmStoreError::CloneUnsupported`] when the volume cannot clone files, and
    /// [`VmStoreError::Io`] or [`VmStoreError::Record`] when a step fails; either way no entry of
    /// `vm/disks` is left.
    pub fn create_disk(&self, image: &UnpackedImage) -> Result<DiskId, VmStoreError> {
        let staging = claim_temporary(&self.tmp()?, "vm-disk")?;
        let placed = self.place_disk(&staging, &image.disk());
        if placed.is_err() {
            // Best effort: the step's error is the one to report.
            let _ = remove_tree(&staging);
        }
        placed
    }

    /// Clones `source` into `staging` and renames `staging` to a new disk's directory.
    fn place_disk(&self, staging: &Path, source: &Path) -> Result<DiskId, VmStoreError> {
        clone_file(source, staging, DISK_FILE, self.layout.data())?;
        let bytes = random_bytes::<16>().map_err(crate::StoreError::from)?;
        let id = DiskId(to_hex(&bytes));
        let disks = self.layout.vm_disks();
        pandra_fs::create_private_dirs(&disks).map_err(io_error(&disks))?;
        let dir = self.layout.vm_disk(&id);
        fs::rename(staging, &dir).map_err(io_error(&dir))?;
        if let Err(error) = sync_dir(&disks) {
            // Best effort: the sync's error is the one to report.
            let _ = remove_tree(&dir);
            return Err(io_error(&disks)(error));
        }
        Ok(id)
    }

    /// Removes the disk `disk` with its policy; a disk that is gone is removed. For a disk no
    /// session's record names yet.
    ///
    /// # Errors
    ///
    /// [`VmStoreError`] when it cannot be moved or deleted.
    pub fn remove_disk(&self, disk: &DiskId) -> Result<(), VmStoreError> {
        if let Some(pending) = self.take_dir(Kind::Disk, &self.layout.vm_disk(disk))? {
            pending.finish().map_err(crate::StoreError::from)?;
        }
        Ok(())
    }

    /// The disk's policy: the default when it has none, a disk that is gone included.
    ///
    /// # Errors
    ///
    /// [`VmStoreError::Record`] when the file is not a record of a policy or cannot be read.
    pub fn read_policy(&self, disk: &DiskId) -> Result<DiskPolicy, VmStoreError> {
        let path = self.policy_path(disk);
        Ok(read_regular_record(&path)?.unwrap_or_default())
    }

    /// Replaces the disk's policy with `policy`, atomically. Only a holder of the home lock that
    /// guards the disk calls it.
    ///
    /// # Errors
    ///
    /// [`VmStoreError::Record`] with [`crate::StoreError::Io`] when it cannot be written, a disk
    /// that is gone included, whose directory is never created.
    pub fn write_policy(&self, disk: &DiskId, policy: &DiskPolicy) -> Result<(), VmStoreError> {
        Ok(write_record(&self.policy_path(disk), policy)?)
    }

    /// Where the disk's policy is kept, which an error about an entry of it names.
    pub fn policy_path(&self, disk: &DiskId) -> PathBuf {
        self.layout.vm_disk(disk).join(POLICY_FILE)
    }
}

/// Clones the file `source` as `name` in `dir`, sharing its blocks.
#[cfg(target_os = "macos")]
fn clone_file(source: &Path, dir: &Path, name: &str, data: &Path) -> Result<(), VmStoreError> {
    use rustix::fs::{CloneFlags, fclonefileat};
    use rustix::io::Errno;

    let from = fs::File::open(source).map_err(io_error(source))?;
    let into = fs::File::open(dir).map_err(io_error(dir))?;
    match fclonefileat(&from, &into, name, CloneFlags::empty()) {
        Ok(()) => Ok(()),
        Err(Errno::NOTSUP | Errno::XDEV) => Err(VmStoreError::CloneUnsupported {
            path: data.to_path_buf(),
        }),
        Err(errno) => Err(io_error(&dir.join(name))(errno.into())),
    }
}

/// Copies the file `source` as `name` in `dir`: only tests reach it, since the VM backend runs
/// on macOS.
#[cfg(not(target_os = "macos"))]
fn clone_file(source: &Path, dir: &Path, name: &str, _data: &Path) -> Result<(), VmStoreError> {
    let to = dir.join(name);
    fs::copy(source, &to).map(drop).map_err(io_error(&to))
}
