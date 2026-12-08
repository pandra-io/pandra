//! The bounds of an image's unpack, each a total over all its layers unless it names one item.

use std::fmt;

/// The most an image may download, as the sum of its layers' compressed sizes.
pub const MAX_IMAGE_DOWNLOAD_BYTES: u64 = 8 << 30;

/// The bounds of an unpack. `Default` gives the values every production unpack of an image uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageLimits {
    /// Over all layers: every byte the decompressors produce, headers and padding included.
    pub decompressed_bytes: u64,
    /// Over all layers: the sizes of every regular file entry read, replaced ones included.
    pub content_bytes: u64,
    /// Over all layers: archive entries read, whiteouts and extension headers included.
    pub entries: u64,
    /// Over all layers, what pass 1 keeps in memory: a fixed charge per name kept (256 bytes),
    /// per directory (256 more), and per attribute (320), plus the bytes of every name, link
    /// target, and attribute name and value kept.
    pub metadata_bytes: u64,
    /// One file.
    pub file_bytes: u64,
    /// One name as the archive has it.
    pub path_bytes: usize,
    /// One name after normalization.
    pub path_components: usize,
    /// The content of one extension header: a GNU long name or long link, or a pax header.
    pub header_bytes: u64,
    /// What the ext4 writer holds for the surviving entries before it writes them: 1,280 bytes per
    /// entry, its entry in its directory, 6,144 for each block of its own an entry has (a
    /// directory, a symbolic link whose target does not fit the inode, and a set of attributes,
    /// each counted), the writer's own copy of every link target, and for every attribute 384
    /// bytes and two copies of its name and value, the root's attributes included.
    pub writer_bytes: u64,
}

impl Default for ImageLimits {
    fn default() -> Self {
        Self {
            decompressed_bytes: 32 << 30,
            content_bytes: 16 << 30,
            entries: 2_000_000,
            metadata_bytes: 512 << 20,
            file_bytes: 4 << 30,
            path_bytes: 4096,
            path_components: 128,
            header_bytes: 1 << 20,
            writer_bytes: 2 << 30,
        }
    }
}

/// What pass 1 charges for each name it keeps, besides the name's bytes: at least what the name's
/// entry and its inode take in memory, twice over for the vectors that double as they grow, with
/// the name's own allocation, which a `const` assertion in `layers.rs` checks. Measured:
/// about 185 bytes per empty file, name included.
pub(crate) const ENTRY_COST: u64 = 256;

/// What pass 1 charges for each directory it keeps, besides its name: the map of its children,
/// whose first node it allocates. Measured: about 380 bytes per directory in a deep
/// chain, name and entry included.
pub(crate) const DIRECTORY_COST: u64 = 256;

/// What pass 1 charges for each extended attribute it keeps, besides its name's and value's
/// bytes: its entry, and for an inode's first, the list and the map slot that hold them. Measured:
/// about 310 bytes for a file's one small attribute.
pub(crate) const ATTRIBUTE_COST: u64 = 320;

/// Which bound an unpack passed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageLimit {
    /// [`ImageLimits::decompressed_bytes`].
    DecompressedBytes,
    /// [`ImageLimits::content_bytes`].
    ContentBytes,
    /// [`ImageLimits::entries`].
    Entries,
    /// [`ImageLimits::metadata_bytes`].
    MetadataBytes,
    /// [`ImageLimits::file_bytes`].
    FileBytes,
    /// [`ImageLimits::path_bytes`].
    PathBytes,
    /// [`ImageLimits::path_components`].
    PathComponents,
    /// [`ImageLimits::header_bytes`].
    HeaderBytes,
    /// [`ImageLimits::writer_bytes`].
    WriterBytes,
}

impl ImageLimit {
    /// The name of the field of [`ImageLimits`] that sets the bound.
    pub fn as_str(self) -> &'static str {
        match self {
            ImageLimit::DecompressedBytes => "decompressed_bytes",
            ImageLimit::ContentBytes => "content_bytes",
            ImageLimit::Entries => "entries",
            ImageLimit::MetadataBytes => "metadata_bytes",
            ImageLimit::FileBytes => "file_bytes",
            ImageLimit::PathBytes => "path_bytes",
            ImageLimit::PathComponents => "path_components",
            ImageLimit::HeaderBytes => "header_bytes",
            ImageLimit::WriterBytes => "writer_bytes",
        }
    }
}

impl fmt::Display for ImageLimit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            ImageLimit::DecompressedBytes => "its layers decompress to too many bytes",
            ImageLimit::ContentBytes => "its files hold too many bytes",
            ImageLimit::Entries => "its layers have too many entries",
            ImageLimit::MetadataBytes => "its names and attributes take too much memory",
            ImageLimit::FileBytes => "a file is too large",
            ImageLimit::PathBytes => "a name is too long",
            ImageLimit::PathComponents => "a name is too deep",
            ImageLimit::HeaderBytes => "an extension header is too large",
            ImageLimit::WriterBytes => "its file system takes too much memory to write",
        };
        f.write_str(text)
    }
}
