//! Unpacking a vendor's package, a gzipped tar file, into an installation's staging directory.
//!
//! The archive's SHA-256 matched the vendor's checksum file before it gets here, so its content is
//! the release's; the checks below still keep every entry inside the destination, as uv's
//! extraction does, because the destination is Pandra's data directory.

use std::fs::{self, File};
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Component, Path, PathBuf};

use flate2::read::GzDecoder;
use pandra_package::Untrusted;
use tar::{Archive, EntryType};

/// The mode of an unpacked file whose owner may execute it.
const EXECUTABLE: u32 = 0o755;
/// The mode of any other unpacked file.
const REGULAR: u32 = 0o644;
/// The bit that makes a file executable by its owner.
const OWNER_EXECUTE: u32 = 0o100;

/// Why a package could not be unpacked. The causes are shown through [`Untrusted`] and not
/// chained, because tar's messages carry the archive's entry names.
#[derive(Debug, thiserror::Error)]
pub enum UnpackError {
    /// The file is not a gzipped tar file.
    #[error("the archive is not a gzipped tar file: {}", Untrusted(.0))]
    Format(io::Error),
    /// An entry could not be unpacked.
    #[error("{operation} {}: {}", Untrusted(.path.display()), Untrusted(.cause))]
    Io {
        /// What failed.
        operation: &'static str,
        /// The entry's name in the archive.
        path: PathBuf,
        /// Why.
        cause: io::Error,
    },
}

/// Unpacks the gzipped tar file `archive` into the existing directory `into`, entry by entry.
///
/// An entry whose name has `..`, or whose parent resolves outside `into` through a link, is
/// refused; a link may point anywhere, but nothing is written through one that leaves `into`.
/// Regular files keep only whether their owner may execute them (0755 or 0644); nothing else,
/// directories and the other kinds tar writes as regular files (devices included) among them, is
/// writable by anyone but its owner.
///
/// # Errors
///
/// [`UnpackError::Format`] when `archive` cannot be read as a gzipped tar file, and
/// [`UnpackError::Io`] naming the first entry that is refused or cannot be written.
pub fn unpack_tar_gz(archive: &Path, into: &Path) -> Result<(), UnpackError> {
    let file = File::open(archive).map_err(UnpackError::Format)?;
    let mut archive = Archive::new(GzDecoder::new(file));
    archive.set_preserve_permissions(false);
    archive.set_mask(0o022);
    archive.set_preserve_mtime(false);
    archive.set_overwrite(false);
    for entry in archive.entries().map_err(UnpackError::Format)? {
        let mut entry = entry.map_err(UnpackError::Format)?;
        // The exact name `unpack_in` writes to, not a lossy spelling of it.
        let path = entry.path().map_err(UnpackError::Format)?.into_owned();
        let failed = |operation, cause| UnpackError::Io {
            operation,
            path: path.clone(),
            cause,
        };
        let regular = entry.header().entry_type() == EntryType::Regular;
        let mode = entry
            .header()
            .mode()
            .map_err(|e| failed("read the mode of", e))?;
        // `unpack_in` skips an entry whose name has `..` and reports it with `false`.
        let unpacked = entry.unpack_in(into).map_err(|e| failed("unpack", e))?;
        if !unpacked {
            return Err(failed(
                "refuse the entry",
                io::Error::other("its name leaves the package"),
            ));
        }
        if regular && !is_empty_name(&path) {
            // The name as `unpack_in` placed it: its leading `/` and `.` parts dropped. The file
            // was just created there, which fails where anything, a link included, was before.
            let target = path
                .components()
                .filter_map(normal)
                .fold(into.to_path_buf(), |dir, part| dir.join(part));
            let mode = if mode & OWNER_EXECUTE == 0 {
                REGULAR
            } else {
                EXECUTABLE
            };
            fs::set_permissions(&target, fs::Permissions::from_mode(mode))
                .map_err(|e| failed("set the mode of", e))?;
        }
    }
    Ok(())
}

/// A name part that `unpack_in` keeps: not a root, a `.`, or a prefix.
fn normal(part: Component<'_>) -> Option<&std::ffi::OsStr> {
    match part {
        Component::Normal(part) => Some(part),
        _ => None,
    }
}

/// Whether `path` names the destination itself, which `unpack_in` skips.
fn is_empty_name(path: &Path) -> bool {
    path.components().find_map(normal).is_none()
}
