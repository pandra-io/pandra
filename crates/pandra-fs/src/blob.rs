//! A directory of files named by the SHA-256 of their contents.

use std::fmt::Write as _;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use sha2::Digest as _;

use crate::read::read_capped;
use crate::write::{FsError, create_private_dirs, io_error, remove_file_if_present, write_atomic};

/// The permissions of a blob: the owner's only.
const FILE_MODE: u32 = 0o600;

/// A content-addressed directory: each file is named by the lowercase hex SHA-256 of its bytes.
///
/// Every read hashes the bytes again, so a file changed after it was written is never returned:
/// it is removed and reads as absent.
#[derive(Debug, Clone)]
pub struct BlobDir {
    dir: PathBuf,
}

impl BlobDir {
    /// The blob directory at `dir`, which is created by the first [`BlobDir::put`].
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// The directory holding the blobs.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Whether a regular file named `sha256` is kept, without reading or checking it; a link
    /// is not followed.
    pub fn contains(&self, sha256: &[u8; 32]) -> bool {
        std::fs::symlink_metadata(self.dir.join(to_hex(sha256))).is_ok_and(|meta| meta.is_file())
    }

    /// The bytes stored under `sha256`, when there are at most `max_bytes` of them and they still
    /// hash to their name.
    ///
    /// A file over `max_bytes` is kept, because another caller may allow more; a file whose bytes
    /// do not match its name is removed.
    ///
    /// # Errors
    ///
    /// [`FsError::Io`] when the file exists but cannot be read or removed.
    pub fn get(&self, sha256: &[u8; 32], max_bytes: u64) -> Result<Option<Vec<u8>>, FsError> {
        let path = self.dir.join(to_hex(sha256));
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(io_error("open the blob", &path)(error)),
        };
        let Some(bytes) = read_capped(file, max_bytes).map_err(io_error("read the blob", &path))?
        else {
            return Ok(None);
        };
        if sha2::Sha256::digest(&bytes).as_slice() == sha256 {
            return Ok(Some(bytes));
        }
        remove_file_if_present(&path).map_err(io_error("remove the mismatching blob", &path))?;
        Ok(None)
    }

    /// Stores `bytes` under their SHA-256, replacing a file of that name, and returns the SHA-256.
    ///
    /// # Errors
    ///
    /// [`FsError::Io`] when the directory cannot be created or the file cannot be written.
    pub fn put(&self, bytes: &[u8]) -> Result<[u8; 32], FsError> {
        create_private_dirs(&self.dir).map_err(io_error("create the blob directory", &self.dir))?;
        let sha256: [u8; 32] = sha2::Sha256::digest(bytes).into();
        write_atomic(&self.dir.join(to_hex(&sha256)), bytes, FILE_MODE)?;
        Ok(sha256)
    }

    /// The SHA-256 of every blob, from the files' names; anything else in the directory, such as
    /// an atomic write's temporary file, is left out. A missing directory has none.
    ///
    /// # Errors
    ///
    /// [`FsError::Io`] when the directory cannot be listed.
    pub fn digests(&self) -> Result<Vec<[u8; 32]>, FsError> {
        // A directory replaced by a link is not looked into, so a removal never reaches its target.
        if std::fs::symlink_metadata(&self.dir).is_ok_and(|metadata| !metadata.is_dir()) {
            return Ok(Vec::new());
        }
        let entries = match std::fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(io_error("list the blobs", &self.dir)(error)),
        };
        let mut digests = Vec::new();
        for entry in entries {
            let entry = entry.map_err(io_error("list the blobs", &self.dir))?;
            if let Some(sha256) = entry.file_name().to_str().and_then(from_hex) {
                digests.push(sha256);
            }
        }
        digests.sort_unstable();
        Ok(digests)
    }

    /// Removes the blob stored under `sha256` and returns the bytes it took; a missing blob took
    /// none. A link in its place is removed as a link.
    ///
    /// # Errors
    ///
    /// [`FsError::Io`] when the file cannot be removed.
    pub fn remove(&self, sha256: &[u8; 32]) -> Result<u64, FsError> {
        let path = self.dir.join(to_hex(sha256));
        let size = match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() => metadata.len(),
            Ok(_) => 0,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(error) => return Err(io_error("read the blob", &path)(error)),
        };
        let removed = remove_file_if_present(&path).map_err(io_error("remove the blob", &path))?;
        Ok(if removed { size } else { 0 })
    }
}

/// The 32 bytes that `name`, 64 lowercase hex digits, spells; `None` for any other name.
fn from_hex(name: &str) -> Option<[u8; 32]> {
    let digits = name.as_bytes();
    if digits.len() != 64 {
        return None;
    }
    let value = |digit: u8| match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        _ => None,
    };
    let mut bytes = [0; 32];
    for (byte, [high, low]) in bytes.iter_mut().zip(digits.as_chunks::<2>().0) {
        *byte = value(*high)? << 4 | value(*low)?;
    }
    Some(bytes)
}

/// The lowercase hex form of `bytes`.
pub fn to_hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut hex, byte| {
            write!(hex, "{byte:02x}").expect("writing to a String cannot fail");
            hex
        })
}
