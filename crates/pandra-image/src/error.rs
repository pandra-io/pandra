//! Why an image cannot be unpacked or written.

use std::path::PathBuf;

use pandra_package::Digest;

use crate::ImageLimit;

/// Why an unpack or a write failed.
///
/// Messages never contain a name from a layer: `path` carries it, and the layer that shows the
/// error escapes it. `layer` is the layer's index from 0.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ImageError {
    /// The image is past a bound of [`ImageLimits`](crate::ImageLimits).
    #[error("the image is past a limit: {limit}")]
    LimitExceeded {
        /// The bound.
        limit: ImageLimit,
    },
    /// A name, or a hard link's target, leaves the image's root.
    #[error("a layer entry would leave the image's root")]
    PathEscapes {
        /// The layer.
        layer: usize,
        /// The entry's name, read lossily.
        path: String,
    },
    /// An entry cannot be applied.
    #[error("a layer entry cannot be applied: {reason}")]
    EntryInvalid {
        /// The layer.
        layer: usize,
        /// The entry's name, read lossily.
        path: String,
        /// Why.
        reason: &'static str,
    },
    /// A layer's uncompressed archive does not hash to its `diff_id`.
    #[error("a layer's content does not match its diff_id")]
    DiffIdMismatch {
        /// The layer.
        layer: usize,
        /// The `diff_id`.
        expected: Digest,
        /// The digest of the archive.
        actual: Digest,
    },
    /// A layer cannot be read as a compressed tar archive.
    #[error("a layer is not a valid archive")]
    Archive {
        /// The layer.
        layer: usize,
        /// What failed.
        #[source]
        source: std::io::Error,
    },
    /// The namespace cannot be written as ext4, such as a device number ext4 does not hold.
    /// The source is `mkext4`'s text, which can quote an entry's name: show it escaped.
    #[error("cannot write the file system")]
    Writer(#[source] mkext4::Error),
    /// A file cannot be read or written.
    #[error("cannot read or write a file")]
    Io {
        /// The file.
        path: PathBuf,
        /// What failed.
        #[source]
        source: std::io::Error,
    },
    /// The unpack was cancelled.
    #[error("cancelled")]
    Cancelled,
}
