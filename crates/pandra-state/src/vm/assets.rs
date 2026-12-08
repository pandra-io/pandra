//! Kernels by pinned version and manifest digest, and the guest's RAM disks by key.

use std::path::PathBuf;

use pandra_package::Digest;

use super::{Kind, StagedPart, StoredPart, VmStore, VmStoreError, regular_file};

/// The kernel's file in its directory.
pub(super) const KERNEL_FILE: &str = "Image";

/// The RAM disk's file in a guest's directory.
pub(super) const INITRD_FILE: &str = "initrd";

/// How many hexadecimal digits of the manifest digest a kernel's directory name ends in.
const KERNEL_DIGITS: usize = 12;

/// Whether `name` is a kernel's directory name: a version of digits and dots, a hyphen, and 12
/// lowercase hexadecimal digits.
pub(super) fn is_kernel_name(name: &str) -> bool {
    name.rsplit_once('-').is_some_and(|(version, digits)| {
        !version.is_empty()
            && version
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte == b'.')
            && pandra_package::is_lower_hex(digits, KERNEL_DIGITS)
    })
}

/// The name of the directory of the kernel `version` whose pinned manifest has `digest`.
pub(crate) fn kernel_name(version: &str, digest: &Digest) -> String {
    format!("{version}-{}", &digest.hex()[..KERNEL_DIGITS])
}

impl StoredPart {
    /// The kernel `version` whose pinned manifest has `digest`, as [`VmStore::parts`] lists it.
    pub fn kernel(version: &str, digest: &Digest) -> StoredPart {
        StoredPart::Kernel(kernel_name(version, digest))
    }

    /// The RAM disk of the guest whose key is `key`, as [`VmStore::parts`] lists it.
    pub fn guest(key: &Digest) -> StoredPart {
        StoredPart::Guest(key.hex())
    }
}

impl VmStore {
    /// The kernel `version` whose pinned manifest has `digest`, when it is stored.
    ///
    /// # Errors
    ///
    /// [`VmStoreError::Io`] when whether it is stored cannot be read.
    pub fn kernel(&self, version: &str, digest: &Digest) -> Result<Option<PathBuf>, VmStoreError> {
        regular_file(self.layout.vm_kernel(version, digest).join(KERNEL_FILE))
    }

    /// The RAM disk of the guest whose key is `guest_key`, when it is stored.
    ///
    /// # Errors
    ///
    /// [`VmStoreError::Io`] when whether it is stored cannot be read.
    pub fn initrd(&self, guest_key: &Digest) -> Result<Option<PathBuf>, VmStoreError> {
        regular_file(self.layout.vm_guest(guest_key).join(INITRD_FILE))
    }

    /// Stages the kernel `version` whose pinned manifest has `digest`; the caller writes `Image`
    /// into the staging directory.
    ///
    /// # Errors
    ///
    /// [`VmStoreError`] when the staging directory cannot be created.
    pub fn stage_kernel(&self, version: &str, digest: &Digest) -> Result<StagedPart, VmStoreError> {
        self.stage(Kind::Kernel, self.layout.vm_kernel(version, digest))
    }

    /// Stages the RAM disk of the guest whose key is `key`; the caller writes `initrd` into the
    /// staging directory and nothing else.
    ///
    /// # Errors
    ///
    /// [`VmStoreError`] when the staging directory cannot be created.
    pub fn stage_guest(&self, key: &Digest) -> Result<StagedPart, VmStoreError> {
        self.stage(Kind::Guest, self.layout.vm_guest(key))
    }
}
