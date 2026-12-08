//! Unpacked images by manifest digest and writer version, and the reference records that find
//! one by the reference a run names.

use std::io;
use std::path::{Path, PathBuf};

use pandra_package::Digest;

use super::{
    FACTS_FILE, ImageFacts, ImageReference, Kind, StagedPart, StoredPart, UnpackedImage, VmStore,
    VmStoreError, io_error, regular_file,
};
use crate::record::{read_regular_record, write_record};
use crate::store::claim_temporary;

/// The root disk's file in an image's or a disk's directory.
pub(super) const DISK_FILE: &str = "disk.img";

/// The name of an image's directory as a part: `<manifest hex>-w<writer>`.
pub(super) fn parse_name(name: &str) -> Option<StoredPart> {
    let (hex, writer) = name.split_once("-w")?;
    let manifest = format!("sha256:{hex}").parse().ok()?;
    // Digits only, so that `+1` or a sign does not name the same writer twice.
    if writer.is_empty() || !writer.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let writer = writer.parse().ok()?;
    Some(StoredPart::Image { manifest, writer })
}

/// The key of the reference record of `reference`: the SHA-256 of its text, in hexadecimal.
fn reference_key(reference: &str) -> String {
    Digest::sha256(reference.as_bytes()).hex()
}

impl VmStore {
    /// The image with `manifest` unpacked by the store's writer version, when its disk and its
    /// facts are there.
    ///
    /// # Errors
    ///
    /// [`VmStoreError::Record`] when its facts cannot be read, and [`VmStoreError::Io`] when
    /// whether its disk is there cannot be read.
    pub fn image(&self, manifest: &Digest) -> Result<Option<UnpackedImage>, VmStoreError> {
        let dir = self.layout.vm_image(manifest, self.writer);
        if regular_file(dir.join(DISK_FILE))?.is_none() {
            return Ok(None);
        }
        let Some(facts) = read_regular_record::<ImageFacts>(&dir.join(FACTS_FILE))? else {
            return Ok(None);
        };
        Ok(Some(UnpackedImage {
            manifest: *manifest,
            dir,
            facts,
        }))
    }

    /// The image the reference record of `reference` names, through [`VmStore::image`].
    ///
    /// # Errors
    ///
    /// [`VmStoreError::Record`] when the record or the image's facts cannot be read, and the
    /// errors of [`VmStore::image`]; `Ok(None)` when there is no record or it names an image that
    /// is gone.
    pub fn image_for(&self, reference: &str) -> Result<Option<UnpackedImage>, VmStoreError> {
        let path = self.layout.vm_image_reference(&reference_key(reference));
        let Some(record) = read_regular_record::<ImageReference>(&path)? else {
            return Ok(None);
        };
        self.image(&record.manifest)
    }

    /// Stages the image with `manifest`; the caller writes `disk.img` into the staging directory
    /// and [`VmStore::write_image_facts`] adds `image.json`.
    ///
    /// # Errors
    ///
    /// [`VmStoreError`] when the staging directory cannot be created.
    pub fn stage_image(&self, manifest: &Digest) -> Result<StagedPart, VmStoreError> {
        self.stage(Kind::Image, self.layout.vm_image(manifest, self.writer))
    }

    /// Writes `facts` into the staged image `staged`.
    ///
    /// # Errors
    ///
    /// [`VmStoreError::Record`] when the record cannot be written.
    pub fn write_image_facts(
        &self,
        staged: &StagedPart,
        facts: &ImageFacts,
    ) -> Result<(), VmStoreError> {
        Ok(write_record(&staged.dir().join(FACTS_FILE), facts)?)
    }

    /// Claims a directory of `tmp/` where an image's layers are downloaded; the caller removes
    /// it.
    ///
    /// # Errors
    ///
    /// [`VmStoreError`] when it cannot be created.
    pub fn claim_layers_dir(&self) -> Result<PathBuf, VmStoreError> {
        Ok(claim_temporary(&self.tmp()?, "vm-layers")?)
    }

    /// Records that `reference` resolved to `manifest`, replacing an earlier record of it
    /// atomically.
    ///
    /// # Errors
    ///
    /// [`VmStoreError`] when the record cannot be written.
    pub fn record_reference(&self, reference: &str, manifest: &Digest) -> Result<(), VmStoreError> {
        let dir = self.layout.vm_image_references();
        pandra_fs::create_private_dirs(&dir).map_err(io_error(&dir))?;
        let record = ImageReference {
            reference: reference.to_owned(),
            manifest: *manifest,
        };
        Ok(write_record(
            &self.layout.vm_image_reference(&reference_key(reference)),
            &record,
        )?)
    }

    /// Every readable reference record with its file, in the order of the files' names; one that
    /// cannot be read is left out.
    ///
    /// # Errors
    ///
    /// [`VmStoreError::Io`] when the directory cannot be listed.
    pub fn references(&self) -> Result<Vec<(PathBuf, ImageReference)>, VmStoreError> {
        let dir = self.layout.vm_image_references();
        let mut files = crate::entries(&dir, |name| {
            name.strip_suffix(".json")
                .is_some_and(|key| pandra_package::is_lower_hex(key, 64))
                .then(|| dir.join(name))
        })
        .map_err(io_error(&dir))?;
        files.sort_unstable();
        Ok(files
            .into_iter()
            .filter_map(|file| match read_regular_record(&file) {
                Ok(Some(record)) => Some((file, record)),
                _ => None,
            })
            .collect())
    }

    /// Removes the reference record `record`; one that is gone is removed.
    ///
    /// # Errors
    ///
    /// [`VmStoreError::Io`] when it cannot be removed.
    pub fn remove_reference(&self, record: &Path) -> Result<(), VmStoreError> {
        match std::fs::remove_file(record) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(io_error(record)(error)),
            _ => Ok(()),
        }
    }
}
