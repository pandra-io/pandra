//! The materialized content of pinned sources, kept in the data directory by the digest the
//! lockfile pins, so a later build, `--offline` included, needs nothing else.

use pandra_fs::{BlobDir, Dirs};
use pandra_package::{Digest, Limits, Materialized, Tree};

use crate::StoreError;

/// The directory below the data directory that holds the sources.
const SOURCES_DIR: &str = "sources/sha256";

/// The most bytes a canonical archive spends on one entry besides its contents: a 512-byte
/// header and up to 511 bytes of padding.
const ARCHIVE_ENTRY_OVERHEAD: u64 = 1024;

/// The bytes a canonical archive ends with.
const ARCHIVE_END: u64 = 1024;

/// What a pinned source's content is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentKind {
    /// A file: instructions or a prompt.
    File,
    /// A directory: a skill.
    Dir,
}

/// The content of pinned sources by digest, in `<data>/sources/sha256`; every read re-hashes.
#[derive(Debug, Clone)]
pub struct SourceStore(BlobDir);

impl SourceStore {
    /// The store in the user's data directory; nothing is created until [`SourceStore::put`].
    pub fn open(dirs: &Dirs) -> Self {
        Self(BlobDir::new(dirs.data_dir().join(SOURCES_DIR)))
    }

    /// Keeps `content`, a directory as its canonical archive, and returns its digest.
    ///
    /// # Errors
    ///
    /// [`StoreError::Io`] when the store cannot be written.
    pub fn put(&self, content: &Materialized) -> Result<Digest, StoreError> {
        let archive;
        let bytes = match content {
            Materialized::File(bytes) => bytes.as_slice(),
            Materialized::Dir(tree) => {
                archive = tree.to_archive();
                archive.as_slice()
            }
        };
        Ok(Digest::from_bytes(self.0.put(bytes)?))
    }

    /// The digest of every source kept.
    ///
    /// # Errors
    ///
    /// [`StoreError::Io`] when the store cannot be listed.
    pub fn digests(&self) -> Result<Vec<Digest>, StoreError> {
        Ok(self
            .0
            .digests()?
            .into_iter()
            .map(Digest::from_bytes)
            .collect())
    }

    /// Removes the source with `digest` and returns the bytes it took.
    ///
    /// # Errors
    ///
    /// [`StoreError::Io`] when it cannot be removed.
    pub fn remove(&self, digest: &Digest) -> Result<u64, StoreError> {
        Ok(self.0.remove(digest.as_bytes())?)
    }

    /// Whether content with `digest` is kept, without reading it: a later [`Self::get`] can still
    /// find it corrupt or over its limits.
    pub fn contains(&self, digest: &Digest) -> bool {
        self.0.contains(digest.as_bytes())
    }

    /// The content with `digest`, read as `kind` within `limits`, or `None` when it is not
    /// there (a file that no longer matches its digest is removed and counts as absent).
    ///
    /// # Errors
    ///
    /// [`StoreError::Io`] when the store cannot be read, and [`StoreError::Corrupt`] when a
    /// directory's bytes are not a canonical archive within `limits`.
    pub fn get(
        &self,
        digest: &Digest,
        kind: ContentKind,
        limits: &Limits,
    ) -> Result<Option<Materialized>, StoreError> {
        let max_bytes = match kind {
            ContentKind::File => limits.max_bytes,
            // `limits` bound the files' contents; their archive adds headers and padding.
            ContentKind::Dir => {
                let entries = u64::try_from(limits.max_entries).unwrap_or(u64::MAX);
                limits
                    .max_bytes
                    .saturating_add(entries.saturating_mul(ARCHIVE_ENTRY_OVERHEAD))
                    .saturating_add(ARCHIVE_END)
            }
        };
        let Some(bytes) = self.0.get(digest.as_bytes(), max_bytes)? else {
            return Ok(None);
        };
        Ok(Some(match kind {
            ContentKind::File => Materialized::File(bytes),
            ContentKind::Dir => {
                let tree =
                    Tree::from_archive(&bytes, limits).map_err(|error| StoreError::Corrupt {
                        digest: *digest,
                        reason: error.to_string(),
                    })?;
                Materialized::Dir(tree)
            }
        }))
    }
}
