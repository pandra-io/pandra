//! Raw downloads kept by their SHA-256.

use pandra_fs::{BlobDir, Dirs};

use crate::HttpError;

/// Downloads named by their SHA-256 in `<cache>/downloads/sha256`, re-hashed on every read.
#[derive(Debug, Clone)]
pub struct DownloadCache(BlobDir);

impl DownloadCache {
    /// The cache in the user's cache directory; nothing is created until [`DownloadCache::put`].
    pub fn new(dirs: &Dirs) -> Self {
        Self(BlobDir::new(dirs.cache_dir().join("downloads/sha256")))
    }

    /// The download with this SHA-256, when it is there with at most `max_bytes` bytes.
    ///
    /// # Errors
    ///
    /// [`HttpError::Cache`] when the cache cannot be read.
    pub fn get(&self, sha256: &[u8; 32], max_bytes: u64) -> Result<Option<Vec<u8>>, HttpError> {
        self.0.get(sha256, max_bytes).map_err(HttpError::Cache)
    }

    /// Keeps `bytes` and returns their SHA-256.
    ///
    /// # Errors
    ///
    /// [`HttpError::Cache`] when the cache cannot be written.
    pub fn put(&self, bytes: &[u8]) -> Result<[u8; 32], HttpError> {
        self.0.put(bytes).map_err(HttpError::Cache)
    }

    /// Removes every download and returns how many there were and the bytes they took.
    ///
    /// # Errors
    ///
    /// [`HttpError::Cache`] when the cache cannot be listed or a download removed; those removed
    /// before stay removed.
    pub fn clear(&self) -> Result<(u32, u64), HttpError> {
        let (mut count, mut bytes) = (0, 0);
        for sha256 in self.0.digests().map_err(HttpError::Cache)? {
            bytes += self.0.remove(&sha256).map_err(HttpError::Cache)?;
            count += 1;
        }
        Ok((count, bytes))
    }
}
