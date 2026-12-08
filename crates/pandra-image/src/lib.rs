//! A container image's layers applied as one namespace on the host, never as files: the regular
//! file of an artifact's layer taken out, the root disk of a VM written as ext4, and the initial
//! RAM disk that starts the guest's Pandra.

mod error;
mod ext4;
mod initrd;
mod layers;
mod limits;

#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's one list of public items, each named by its defining module"
)]
pub use {
    error::ImageError,
    ext4::{DISK_BYTES, WRITER_VERSION, write_root_disk},
    initrd::write_initrd,
    layers::{Compression, Layer, extract_file},
    limits::{ImageLimit, ImageLimits, MAX_IMAGE_DOWNLOAD_BYTES},
};
