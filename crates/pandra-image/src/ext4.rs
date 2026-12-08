//! The root disk: an image's surviving namespace written as one flat ext4 file system with a
//! journal, sequentially, into a sparse file.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::{FileExt as _, OpenOptionsExt as _};
use std::path::Path;

use mkext4::build::ImageWriter;
use mkext4::{FsBuilder, InodeHandle, Meta, Options, ROOT, RegionSink, SpecialKind};
use pandra_fs::CancelToken;
use sha2::Digest as _;

use crate::layers::{EntryKind, EntrySink, Metadata, Namespace, NodeId};
use crate::{ImageError, ImageLimit, ImageLimits, Layer};

/// Raised whenever the bytes written for the same layers change: the crate's version, an option,
/// or the fixed directories. Part of an unpacked image's directory name.
pub const WRITER_VERSION: u32 = 1;

/// The logical size of a root disk: 64 GiB.
pub const DISK_BYTES: u64 = 64 << 30;

/// The time of every directory Pandra adds and of the file system itself, 2026-01-01T00:00:00Z,
/// so the same layers give the same bytes.
const FS_EPOCH: i64 = 1_767_225_600;

/// The directories every root disk has, whatever the image has, in the order they are made, with
/// their mode and owner; an image's own directory keeps its metadata and children.
const FIXED_DIRECTORIES: [(&str, u16, u32); 7] = [
    ("home", 0o755, 0),
    // The base image's `agent`, whose IDs process 1 rewrites.
    ("home/agent", 0o755, 1000),
    ("run", 0o755, 0),
    ("tmp", 0o1777, 0),
    ("proc", 0o555, 0),
    ("sys", 0o555, 0),
    ("dev", 0o755, 0),
];

/// Writes the root disk of an image with a logical size of `disk_bytes`, a positive multiple of
/// 4,096. `to` is created new; on every error, cancellation included, it is removed again.
/// Blocking.
///
/// # Errors
///
/// The errors of applying the layers; [`ImageError::Writer`] when the namespace does not fit
/// ext4 or `disk_bytes`; [`ImageError::Io`] when `to` exists or cannot be written.
pub fn write_root_disk(
    layers: &[Layer<'_>],
    to: &Path,
    disk_bytes: u64,
    limits: &ImageLimits,
    cancel: &CancelToken,
) -> Result<(), ImageError> {
    let mut namespace = Namespace::read(layers, limits, cancel)?;
    // mkext4 writes the root's lost+found itself, and a second entry of that name corrupts the
    // directory.
    namespace.yield_lost_and_found()?;
    for (path, mode, owner) in FIXED_DIRECTORIES {
        let meta = Metadata {
            mode,
            uid: owner,
            gid: owner,
            mtime: FS_EPOCH,
        };
        namespace.ensure_directory(path, meta);
    }
    check_writer_bytes(&namespace, limits.writer_bytes)?;
    let mut uuid = sha2::Sha256::new();
    for layer in layers {
        uuid.update(layer.diff_id.as_bytes());
    }
    let uuid: [u8; 32] = uuid.finalize().into();
    let mut fs_uuid = [0; 16];
    fs_uuid.copy_from_slice(&uuid[..16]);
    let io_error = |source| ImageError::Io {
        path: to.to_path_buf(),
        source,
    };
    let writer_error = |error| match error {
        mkext4::Error::Io(source) => io_error(source),
        other => ImageError::Writer(other),
    };
    let mut builder =
        FsBuilder::new(Options::new(disk_bytes, fs_uuid, FS_EPOCH)).map_err(writer_error)?;
    let contents = declare(&namespace, &mut builder).map_err(writer_error)?;
    let layout = builder.seal().map_err(writer_error)?;
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(to)
        .map_err(io_error)?;
    let mut sink = DiskFile {
        file,
        len: layout.image_len(),
    };
    let written = (|| {
        sink.file.set_len(sink.len).map_err(io_error)?;
        let writer = layout.writer(&mut sink).map_err(writer_error)?;
        let mut filler = Filler {
            writer,
            contents,
            to,
        };
        namespace.fill(layers, &mut filler, cancel)?;
        filler.writer.finish().map_err(writer_error)?;
        sink.file.sync_all().map_err(io_error)
    })();
    if written.is_err() {
        // The error is the one reported; a file left behind lies in the caller's directory.
        let _ = fs::remove_file(to);
    }
    written
}

/// What the writer holds for each surviving entry until it is done: its records and the inode it
/// renders. Measured with `mkext4` 0.0.4: about 1,100 bytes per empty file.
const WRITER_ENTRY_COST: u64 = 1_280;

/// What the writer holds more for each block of its own an entry has: a directory, a symbolic link
/// whose target does not fit the inode, and an inode's attributes, each one; the root's
/// attributes too. Measured: about
/// 5,500 bytes per empty directory and per link with a 90-byte target, 5,900 per directory in a
/// deep chain.
const WRITER_BLOCK_COST: u64 = 6_144;

/// What the writer holds for each attribute besides its block and two copies of its name and
/// value, at worst: its 56-byte record in a list that doubles as it grows (112), the allocations of
/// the name and the value (32 each at least), and the same again for the copy that sealing keeps
/// for the block (56 and 64), rounded up. Measured: 5,000 files of 129 small
/// attributes each, just past a doubling, held about 138 bytes per attribute in the writer; a link
/// with a 4,000-byte target and a 4,040-byte attribute about 17,800 bytes in all.
const WRITER_ATTRIBUTE_COST: u64 = 384;

/// The longest symbolic link target ext4 keeps in the inode itself.
const INODE_LINK_TARGET: usize = 59;

/// Refuses a namespace whose writing would hold more than `limit` bytes, before anything of it
/// is declared.
fn check_writer_bytes(namespace: &Namespace, limit: u64) -> Result<(), ImageError> {
    let block = |taken: bool| if taken { WRITER_BLOCK_COST } else { 0 };
    let bytes = |len: usize| u64::try_from(len).unwrap_or(u64::MAX);
    // The attributes' block, and the writer's two copies of each name and value.
    let attributes = |xattrs: &[(String, Vec<u8>)]| {
        xattrs
            .iter()
            .fold(block(!xattrs.is_empty()), |sum, (name, value)| {
                sum + WRITER_ATTRIBUTE_COST + 2 * (bytes(name.len()) + bytes(value.len()))
            })
    };
    let mut total = attributes(namespace.root().1);
    for entry in namespace.entries() {
        // A link's target: the writer's own copy, and a block when it does not fit the inode.
        let target = match entry.kind {
            EntryKind::Symlink { target } => {
                bytes(target.len()) + block(target.len() > INODE_LINK_TARGET)
            }
            _ => 0,
        };
        let held =
            block(matches!(entry.kind, EntryKind::Directory)) + target + attributes(entry.xattrs);
        // Its entry in its directory's blocks: an 8-byte header and the name, rounded to 4 bytes.
        let dirent = bytes(8 + entry.name.len().next_multiple_of(4));
        total = total.saturating_add(WRITER_ENTRY_COST + held + dirent);
        if total > limit {
            return Err(ImageError::LimitExceeded {
                limit: ImageLimit::WriterBytes,
            });
        }
    }
    Ok(())
}

/// Declares the root's metadata and every surviving entry in `entries`' order; returns the
/// handle of each file that has content to fill.
fn declare(
    namespace: &Namespace,
    builder: &mut FsBuilder,
) -> mkext4::Result<HashMap<NodeId, InodeHandle>> {
    let meta = |meta: Metadata| Meta::new(meta.mode, meta.uid, meta.gid, (meta.mtime, 0));
    let (root, attributes) = namespace.root();
    builder.set_meta(ROOT, meta(root))?;
    for (name, value) in attributes {
        builder.set_xattr(ROOT, name, value)?;
    }
    let mut handles = HashMap::from([(NodeId::ROOT, ROOT)]);
    let mut contents = HashMap::new();
    for entry in namespace.entries() {
        let parent = handles[&entry.parent];
        let name = entry.name;
        let handle = match entry.kind {
            EntryKind::Directory => builder.mkdir(parent, name, meta(entry.meta))?,
            EntryKind::File { size } => {
                let handle = builder.file(parent, name, meta(entry.meta), size)?;
                if size > 0 {
                    contents.insert(entry.node, handle);
                }
                handle
            }
            EntryKind::Symlink { target } => {
                builder.symlink(parent, name, target, meta(entry.meta))?
            }
            EntryKind::CharDevice { major, minor } => builder.mknod(
                parent,
                name,
                meta(entry.meta),
                SpecialKind::Char { major, minor },
            )?,
            EntryKind::BlockDevice { major, minor } => builder.mknod(
                parent,
                name,
                meta(entry.meta),
                SpecialKind::Block { major, minor },
            )?,
            EntryKind::Fifo => builder.mknod(parent, name, meta(entry.meta), SpecialKind::Fifo)?,
            EntryKind::HardLink { to } => {
                builder.hardlink(parent, name, handles[&to])?;
                continue;
            }
        };
        for (attribute, value) in entry.xattrs {
            builder.set_xattr(handle, attribute, value)?;
        }
        handles.insert(entry.node, handle);
    }
    Ok(contents)
}

/// The disk's file, already as long as the image: zeros are left as holes.
struct DiskFile {
    file: File,
    len: u64,
}

impl RegionSink for DiskFile {
    fn data(&mut self, offset: u64, bytes: &[u8]) -> io::Result<()> {
        self.within(offset, u64::try_from(bytes.len()).unwrap_or(u64::MAX))?;
        self.file.write_all_at(bytes, offset)
    }

    fn zeros(&mut self, offset: u64, len: u64) -> io::Result<()> {
        self.within(offset, len)
    }
}

impl DiskFile {
    /// Refuses a region past the image's end, which would grow the file.
    fn within(&self, offset: u64, len: u64) -> io::Result<()> {
        if offset.saturating_add(len) > self.len {
            return Err(io::Error::other("a region past the image's end"));
        }
        Ok(())
    }
}

/// Fills each file through the writer, which takes the files in the order they were declared,
/// so the data lands at ascending offsets.
struct Filler<'w> {
    writer: ImageWriter<'w, &'w mut DiskFile>,
    /// The files with content; an empty file has nothing to fill.
    contents: HashMap<NodeId, InodeHandle>,
    to: &'w Path,
}

impl EntrySink for Filler<'_> {
    fn content(&mut self, node: NodeId, mut content: &mut dyn Read) -> Result<(), ImageError> {
        let Some(&handle) = self.contents.get(&node) else {
            return Ok(());
        };
        // A failed read of the layer is reported by `fill`, which kept it; this is the writer's.
        self.writer
            .fill(handle, &mut content)
            .map_err(|error| match error {
                mkext4::Error::Io(source) => ImageError::Io {
                    path: self.to.to_path_buf(),
                    source,
                },
                other => ImageError::Writer(other),
            })
    }
}
