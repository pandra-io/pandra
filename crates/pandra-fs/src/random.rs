//! Random bytes from the operating system.

use std::fs::File;
use std::io::Read as _;
use std::path::Path;

use crate::write::{FsError, io_error};

/// The operating system's random source.
const URANDOM: &str = "/dev/urandom";

/// Reads `N` random bytes from `/dev/urandom`.
///
/// # Errors
///
/// [`FsError::Io`] when the source cannot be opened or read.
pub fn random_bytes<const N: usize>() -> Result<[u8; N], FsError> {
    let path = Path::new(URANDOM);
    let mut bytes = [0; N];
    File::open(path)
        .and_then(|mut source| source.read_exact(&mut bytes))
        .map_err(io_error("read random bytes", path))?;
    Ok(bytes)
}
