//! Pass 1: every layer's headers read in order, with every bound charged as it is read, and the
//! readers that decompress, count, and hash a layer.

use std::borrow::Cow;
use std::cell::Cell;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};

use pandra_fs::CancelToken;
use pandra_package::Digest;
use sha2::Digest as _;
use tar::EntryType;

use super::{
    Compression, IMPLICIT, Kind, Layer, MAX_LINK_TARGET, MAX_NAME, Metadata, Namespace, New,
    NodeId, OPAQUE, WHITEOUT, directory, slot,
};
use crate::limits::{ATTRIBUTE_COST, DIRECTORY_COST, ENTRY_COST};
use crate::{ImageError, ImageLimit, ImageLimits};

/// What the extension headers before an entry said about it.
#[derive(Debug, Default)]
struct Pending {
    any: bool,
    long_name: Option<Vec<u8>>,
    long_link: Option<Vec<u8>>,
    pax_path: Option<Vec<u8>>,
    pax_link: Option<Vec<u8>>,
    pax_size: Option<u64>,
    uid: Option<u64>,
    gid: Option<u64>,
    xattrs: Vec<(String, Vec<u8>)>,
    /// What `xattrs` take in ext4's attribute area.
    xattr_room: usize,
}

/// The bytes the decompressors produced over every layer, counted by the reader under the
/// archive reader.
#[derive(Default)]
struct Decompressed {
    total: Cell<u64>,
    /// Set when the counting reader refused, so the archive error it causes is told apart.
    exceeded: Cell<bool>,
}

/// The other totals of one unpack, over every layer.
struct Totals<'l> {
    limits: &'l ImageLimits,
    content: u64,
    entries: u64,
    metadata: u64,
}

impl Totals<'_> {
    fn add(total: &mut u64, amount: u64, limit: u64, which: ImageLimit) -> Result<(), ImageError> {
        *total = total.saturating_add(amount);
        if *total > limit {
            return Err(ImageError::LimitExceeded { limit: which });
        }
        Ok(())
    }

    fn charge_metadata(&mut self, amount: u64) -> Result<(), ImageError> {
        let limit = self.limits.metadata_bytes;
        Self::add(&mut self.metadata, amount, limit, ImageLimit::MetadataBytes)
    }

    /// What keeping `name` costs, with `extra` for what it holds: a link target's bytes, or
    /// `DIRECTORY_COST`; attributes are charged as their pax records are read.
    fn charge_name(&mut self, name: &str, extra: u64) -> Result<(), ImageError> {
        self.charge_metadata(ENTRY_COST + len64(name.len()) + extra)
    }
}

pub(super) fn len64(len: usize) -> u64 {
    u64::try_from(len).unwrap_or(u64::MAX)
}

/// The layer being read and the name of the entry at hand, for errors.
struct At<'p> {
    layer: usize,
    path: &'p [u8],
}

impl At<'_> {
    fn invalid(&self, reason: &'static str) -> ImageError {
        ImageError::EntryInvalid {
            layer: self.layer,
            path: String::from_utf8_lossy(self.path).into_owned(),
            reason,
        }
    }

    fn escapes(&self) -> ImageError {
        ImageError::PathEscapes {
            layer: self.layer,
            path: String::from_utf8_lossy(self.path).into_owned(),
        }
    }
}

impl Namespace {
    /// Pass 1: reads every layer's headers in order.
    pub(crate) fn read(
        layers: &[Layer<'_>],
        limits: &ImageLimits,
        cancel: &CancelToken,
    ) -> Result<Namespace, ImageError> {
        let mut namespace = Namespace::new();
        let decompressed = Decompressed::default();
        let mut totals = Totals {
            limits,
            content: 0,
            entries: 0,
            metadata: 0,
        };
        for (index, layer) in layers.iter().enumerate() {
            namespace.read_layer(index, layer, &decompressed, &mut totals, cancel)?;
        }
        Ok(namespace)
    }

    fn read_layer(
        &mut self,
        index: usize,
        layer: &Layer<'_>,
        decompressed: &Decompressed,
        totals: &mut Totals<'_>,
        cancel: &CancelToken,
    ) -> Result<(), ImageError> {
        let layer_number = u32::try_from(index).map_err(|_| ImageError::LimitExceeded {
            limit: ImageLimit::Entries,
        })?;
        let counted = Counted {
            inner: open_layer(layer, cancel)?,
            total: &decompressed.total,
            limit: totals.limits.decompressed_bytes,
            exceeded: &decompressed.exceeded,
        };
        let mut hashed = Hashed {
            inner: counted,
            hasher: sha2::Sha256::new(),
        };
        let archive_error = |source: io::Error| {
            if cancel.is_cancelled() {
                ImageError::Cancelled
            } else if decompressed.exceeded.get() {
                ImageError::LimitExceeded {
                    limit: ImageLimit::DecompressedBytes,
                }
            } else {
                ImageError::Archive {
                    layer: index,
                    source,
                }
            }
        };
        {
            let mut archive = tar::Archive::new(&mut hashed);
            let entries = archive.entries().map_err(archive_error)?.raw(true);
            let mut pending = Pending::default();
            for (position, entry) in (0u64..).zip(entries) {
                cancel.check().map_err(|_| ImageError::Cancelled)?;
                let mut entry = entry.map_err(archive_error)?;
                let limit = totals.limits.entries;
                Totals::add(&mut totals.entries, 1, limit, ImageLimit::Entries)?;
                let entry_type = entry.header().entry_type();
                if entry_type.is_gnu_longname()
                    || entry_type.is_gnu_longlink()
                    || entry_type.is_pax_local_extensions()
                    || entry_type.is_pax_global_extensions()
                {
                    // The size is checked before a byte of the content is read.
                    if entry.size() > totals.limits.header_bytes {
                        return Err(ImageError::LimitExceeded {
                            limit: ImageLimit::HeaderBytes,
                        });
                    }
                    if entry_type.is_pax_global_extensions() {
                        continue;
                    }
                    let mut content = Vec::new();
                    entry.read_to_end(&mut content).map_err(archive_error)?;
                    pending.any = true;
                    let at = At {
                        layer: index,
                        path: b"",
                    };
                    read_extension(entry_type, content, &mut pending, totals, &at)?;
                    continue;
                }
                let pending = std::mem::take(&mut pending);
                self.apply(&entry, pending, (layer_number, position), index, totals)?;
            }
            if pending.any {
                return Err(At {
                    layer: index,
                    path: b"",
                }
                .invalid("an extension header with no entry after it"));
            }
        }
        // The padding after the archive's end belongs to the diff_id and to the decompressed total.
        io::copy(&mut hashed, &mut io::sink()).map_err(archive_error)?;
        let actual = Digest::from_bytes(hashed.hasher.finalize().into());
        if actual != layer.diff_id {
            return Err(ImageError::DiffIdMismatch {
                layer: index,
                expected: layer.diff_id,
                actual,
            });
        }
        Ok(())
    }

    /// Applies one entry that is not an extension header.
    fn apply<R: Read>(
        &mut self,
        entry: &tar::Entry<'_, R>,
        pending: Pending,
        (layer, position): (u32, u64),
        index: usize,
        totals: &mut Totals<'_>,
    ) -> Result<(), ImageError> {
        let header = entry.header();
        let header_path = header.path_bytes();
        let raw: Cow<'_, [u8]> = match pending.pax_path.or(pending.long_name) {
            Some(name) => Cow::Owned(name),
            None => header_path,
        };
        let at = At {
            layer: index,
            path: &raw,
        };
        let archive = |source: io::Error| ImageError::Archive {
            layer: index,
            source,
        };
        if pending.pax_size.is_some_and(|size| size != entry.size()) {
            return Err(at.invalid("a pax size that differs from the header's"));
        }
        if raw.len() > totals.limits.path_bytes {
            return Err(ImageError::LimitExceeded {
                limit: ImageLimit::PathBytes,
            });
        }
        let components = normalize(&raw, totals.limits.path_components, &at)?;
        let uid = owner(pending.uid, header.uid().map_err(archive)?, &at)?;
        let gid = owner(pending.gid, header.gid().map_err(archive)?, &at)?;
        let meta = Metadata {
            mode: u16::try_from(header.mode().map_err(archive)? & 0o7777)
                .expect("permission bits fit u16"),
            uid,
            gid,
            mtime: i64::try_from(header.mtime().map_err(archive)?).unwrap_or(i64::MAX),
        };
        let entry_type = header.entry_type();
        let xattrs = pending.xattrs;
        // A regular entry's content is charged whatever it turns out to be, a whiteout included.
        if entry_type.is_file() || entry_type == EntryType::Continuous {
            if entry.size() > totals.limits.file_bytes {
                return Err(ImageError::LimitExceeded {
                    limit: ImageLimit::FileBytes,
                });
            }
            let limit = totals.limits.content_bytes;
            Totals::add(
                &mut totals.content,
                entry.size(),
                limit,
                ImageLimit::ContentBytes,
            )?;
        }
        let Some((last, parents)) = components.split_last() else {
            if entry_type != EntryType::Directory {
                return Err(at.invalid("the root is not a directory"));
            }
            totals.charge_name("", 0)?;
            self.inodes[0].meta = meta;
            self.set_xattrs(NodeId::ROOT, xattrs);
            return Ok(());
        };
        // A whiteout creates no parent: under one that is gone, or that this layer replaced with
        // something that is not a directory, it hides nothing, whatever the order.
        let marker = *last == OPAQUE || last.starts_with(WHITEOUT);
        let mut dir = NodeId::ROOT;
        for component in parents {
            dir = match self.child(dir, component) {
                Some(id) if self.is_dir(self.names[slot(id)].node) => self.names[slot(id)].node,
                Some(_) | None if marker => return Ok(()),
                Some(_) => return Err(at.invalid("a parent is not a directory")),
                None => {
                    totals.charge_name(component, DIRECTORY_COST)?;
                    self.add(dir, component, New::Inode(directory(), IMPLICIT), layer)?
                }
            };
        }
        if *last == OPAQUE {
            self.hide_children(dir, layer);
            return Ok(());
        }
        if let Some(hidden) = last.strip_prefix(WHITEOUT) {
            if let Some(id) = self.child(dir, hidden) {
                self.hide(id, layer);
            }
            return Ok(());
        }
        let link_name = pending
            .pax_link
            .or(pending.long_link)
            .map(Cow::Owned)
            .or_else(|| header.link_name_bytes());
        let link_name = link_name.map(Cow::into_owned);
        let new = self.new_entry(entry, link_name, meta, (layer, position), totals, &at)?;
        let extra = match &new {
            New::Inode(Kind::Symlink { target }, _) => len64(target.len()),
            New::Inode(Kind::Directory { .. }, _) => DIRECTORY_COST,
            _ => 0,
        };
        totals.charge_name(last, extra)?;
        let node = self.declare(dir, last, new, layer)?;
        if let Some(node) = node {
            self.set_xattrs(node, xattrs);
        }
        Ok(())
    }

    /// What a regular file, a directory, a link, a device, or a FIFO entry adds (steps 7 and 9 to
    /// 12).
    fn new_entry<R: Read>(
        &self,
        entry: &tar::Entry<'_, R>,
        link_name: Option<Vec<u8>>,
        meta: Metadata,
        (layer, position): (u32, u64),
        totals: &mut Totals<'_>,
        at: &At<'_>,
    ) -> Result<New, ImageError> {
        let header = entry.header();
        let entry_type = header.entry_type();
        let archive = |source: io::Error| ImageError::Archive {
            layer: at.layer,
            source,
        };
        Ok(
            if entry_type.is_file() || entry_type == EntryType::Continuous {
                New::Inode(
                    Kind::File {
                        size: entry.size(),
                        layer,
                        position,
                    },
                    meta,
                )
            } else if entry_type.is_dir() {
                New::Inode(directory(), meta)
            } else if entry_type.is_symlink() {
                let target = link_name
                    .and_then(|bytes| String::from_utf8(bytes).ok())
                    .filter(|target| {
                        !target.is_empty()
                            && !target.contains('\0')
                            && target.len() <= MAX_LINK_TARGET
                    })
                    .ok_or_else(|| at.invalid("a link target ext4 cannot hold"))?;
                New::Inode(
                    Kind::Symlink {
                        target: target.into_boxed_str(),
                    },
                    meta,
                )
            } else if entry_type.is_hard_link() {
                let target = link_name.unwrap_or_default();
                if target.len() > totals.limits.path_bytes {
                    return Err(ImageError::LimitExceeded {
                        limit: ImageLimit::PathBytes,
                    });
                }
                let target = normalize(&target, totals.limits.path_components, at)?;
                let id = self
                    .lookup(&target)
                    .ok_or_else(|| at.invalid("a hard link to a missing entry"))?;
                let node = self.names[slot(id)].node;
                if self.is_dir(node) {
                    return Err(at.invalid("a hard link to a directory"));
                }
                New::Link(node)
            } else if entry_type.is_character_special() || entry_type.is_block_special() {
                let major = header.device_major().map_err(archive)?.unwrap_or(0);
                let minor = header.device_minor().map_err(archive)?.unwrap_or(0);
                let kind = if entry_type.is_character_special() {
                    Kind::Char { major, minor }
                } else {
                    Kind::Block { major, minor }
                };
                New::Inode(kind, meta)
            } else if entry_type.is_fifo() {
                New::Inode(Kind::Fifo, meta)
            } else {
                return Err(at.invalid("an entry type pandra does not apply"));
            },
        )
    }
}

/// An owner from a pax record or the header, which ext4 holds in 32 bits.
fn owner(pax: Option<u64>, header: u64, at: &At<'_>) -> Result<u32, ImageError> {
    u32::try_from(pax.unwrap_or(header)).map_err(|_| at.invalid("an owner ext4 cannot hold"))
}

/// `raw` split into components within the root: empty components and `.` dropped, `..` taking
/// the one before it, a leading `/` dropped.
fn normalize<'r>(raw: &'r [u8], max: usize, at: &At<'_>) -> Result<Vec<&'r str>, ImageError> {
    let mut components: Vec<&str> = Vec::new();
    for component in raw.split(|byte| *byte == b'/') {
        match component {
            b"" | b"." => {}
            b".." => {
                if components.pop().is_none() {
                    return Err(at.escapes());
                }
            }
            _ => {
                let text = std::str::from_utf8(component)
                    .ok()
                    .filter(|text| text.len() <= MAX_NAME && !text.contains('\0'))
                    .ok_or_else(|| at.invalid("a name ext4 cannot hold"))?;
                components.push(text);
            }
        }
    }
    if components.len() > max {
        return Err(ImageError::LimitExceeded {
            limit: ImageLimit::PathComponents,
        });
    }
    Ok(components)
}

/// The most bytes of attributes one ext4 inode is sure to hold: one attribute block, 4,096 bytes
/// less its 32-byte header and 4-byte terminator, as if none stayed in the inode.
const XATTR_ROOM: usize = 4096 - 36;

/// The attribute namespaces ext4 holds, by the prefix of their names.
const XATTR_NAMESPACES: [&str; 4] = ["user.", "trusted.", "security.", "system."];

/// Reads an extension header's content into what the next entry takes from it, charging each
/// attribute to the metadata total as it is read.
fn read_extension(
    entry_type: EntryType,
    mut content: Vec<u8>,
    pending: &mut Pending,
    totals: &mut Totals<'_>,
    at: &At<'_>,
) -> Result<(), ImageError> {
    if entry_type.is_gnu_longname() || entry_type.is_gnu_longlink() {
        let end = content
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(content.len());
        content.truncate(end);
        if entry_type.is_gnu_longname() {
            pending.long_name = Some(content);
        } else {
            pending.long_link = Some(content);
        }
        return Ok(());
    }
    let unreadable = || at.invalid("a pax header pandra cannot read");
    let number = |value: &[u8]| -> Result<u64, ImageError> {
        std::str::from_utf8(value)
            .ok()
            .and_then(|text| text.parse().ok())
            .ok_or_else(unreadable)
    };
    let mut rest = content.as_slice();
    while !rest.is_empty() {
        let (key, value) = pax_record(&mut rest).ok_or_else(unreadable)?;
        let key = std::str::from_utf8(key).map_err(|_| unreadable())?;
        match key {
            "path" => pending.pax_path = Some(value.to_vec()),
            "linkpath" => pending.pax_link = Some(value.to_vec()),
            "size" => pending.pax_size = Some(number(value)?),
            "uid" => pending.uid = Some(number(value)?),
            "gid" => pending.gid = Some(number(value)?),
            _ if key.starts_with("GNU.sparse.") => {
                return Err(at.invalid("an entry type pandra does not apply"));
            }
            _ => {
                if let Some(name) = key.strip_prefix("SCHILY.xattr.") {
                    keep_attribute(name, value, pending, totals, at)?;
                }
            }
        }
    }
    Ok(())
}

/// Keeps one attribute for the next entry, refused when ext4 cannot hold its name or the
/// entry's attributes together.
fn keep_attribute(
    name: &str,
    value: &[u8],
    pending: &mut Pending,
    totals: &mut Totals<'_>,
    at: &At<'_>,
) -> Result<(), ImageError> {
    let suffix = XATTR_NAMESPACES
        .iter()
        .find_map(|prefix| name.strip_prefix(prefix))
        .filter(|suffix| suffix.len() <= MAX_NAME)
        .ok_or_else(|| at.invalid("an attribute ext4 cannot hold"))?;
    let converted;
    let value = if ACL_NAMES.contains(&name) {
        converted = ext4_acl(value).ok_or_else(|| at.invalid("an ACL pandra cannot read"))?;
        converted.as_slice()
    } else {
        value
    };
    // An entry and its value, each rounded to 4 bytes, as ext4 lays them out.
    pending.xattr_room += 16 + suffix.len().next_multiple_of(4) + value.len().next_multiple_of(4);
    if pending.xattr_room > XATTR_ROOM {
        return Err(at.invalid("attributes ext4 cannot hold"));
    }
    totals.charge_metadata(ATTRIBUTE_COST + len64(name.len()) + len64(value.len()))?;
    pending.xattrs.push((name.to_owned(), value.to_vec()));
    Ok(())
}

/// The attributes that hold a POSIX ACL, which ext4 stores in a format of its own.
const ACL_NAMES: [&str; 2] = ["system.posix_acl_access", "system.posix_acl_default"];

/// A POSIX ACL in Linux's attribute format (version 2: a 4-byte header, then 8-byte entries of
/// tag, permissions, and ID) in ext4's (version 1: the owner, group, mask, and other entries
/// without their ID), as e2fsprogs converts it; `None` for a value that is not such an ACL.
fn ext4_acl(value: &[u8]) -> Option<Vec<u8>> {
    const ENTRY: usize = 8;
    let (header, entries) = value.split_first_chunk::<4>()?;
    let (entries, rest) = entries.as_chunks::<ENTRY>();
    if u32::from_le_bytes(*header) != 2 || !rest.is_empty() {
        return None;
    }
    let mut out = 1u32.to_le_bytes().to_vec();
    for entry in entries {
        let tag = u16::from_le_bytes([entry[0], entry[1]]);
        match tag {
            // The owning user, the owning group, the mask, and others: no ID.
            0x01 | 0x04 | 0x10 | 0x20 => out.extend_from_slice(&entry[..4]),
            // A named user or group.
            0x02 | 0x08 => out.extend_from_slice(entry),
            _ => return None,
        }
    }
    Some(out)
}

/// The key and value of the pax record at the start of `rest`, `<length> <key>=<value>\n`, read by
/// its length, so a value may hold any byte; `rest` moves past it.
fn pax_record<'c>(rest: &mut &'c [u8]) -> Option<(&'c [u8], &'c [u8])> {
    let space = rest.iter().take(20).position(|byte| *byte == b' ')?;
    let len: usize = std::str::from_utf8(&rest[..space]).ok()?.parse().ok()?;
    let record = rest.get(..len)?;
    let body = record.get(space + 1..)?.strip_suffix(b"\n")?;
    let equals = body.iter().position(|byte| *byte == b'=')?;
    *rest = &rest[len..];
    Some((&body[..equals], &body[equals + 1..]))
}

/// The layer's file, decompressed.
/// The layer's file, decompressed, its every read of the file failing once `cancel` is cancelled,
/// so a large entry skipped, a skippable zstd frame, or the data after the archive's end stop the
/// unpack as an entry does; a read of the file yields at most 8 KiB of it.
pub(super) fn open_layer<'c>(
    layer: &Layer<'_>,
    cancel: &'c CancelToken,
) -> Result<Box<dyn Read + 'c>, ImageError> {
    let file = File::open(layer.path).map_err(|source| ImageError::Io {
        path: layer.path.to_path_buf(),
        source,
    })?;
    // Under the decompressor, so that every read of the file checks, a skipped frame's included.
    let reader = BufReader::new(Cancelling {
        inner: file,
        cancel,
    });
    Ok(match layer.compression {
        Compression::Gzip => Box::new(flate2::bufread::MultiGzDecoder::new(reader)),
        Compression::Zstd => Box::new(Zstd {
            source: reader,
            decoder: ruzstd::decoding::FrameDecoder::new(),
            in_frame: false,
        }),
    })
}

/// Fails a read once `cancel` is cancelled.
struct Cancelling<'c, R> {
    inner: R,
    cancel: &'c CancelToken,
}

impl<R: Read> Read for Cancelling<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.is_cancelled() {
            return Err(io::Error::other("cancelled"));
        }
        self.inner.read(buf)
    }
}

/// zstd frames one after another, skippable frames skipped, as `zstd -d` reads a stream.
struct Zstd<R> {
    source: R,
    decoder: ruzstd::decoding::FrameDecoder,
    in_frame: bool,
}

impl<R: BufRead> Read for Zstd<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        use ruzstd::decoding::BlockDecodingStrategy;
        use ruzstd::decoding::errors::{FrameDecoderError, ReadFrameHeaderError};

        loop {
            if self.in_frame {
                if self.decoder.can_collect() > 0 {
                    return self.decoder.read(buf);
                }
                if !self.decoder.is_finished() {
                    self.decoder
                        .decode_blocks(&mut self.source, BlockDecodingStrategy::UptoBlocks(1))
                        .map_err(io::Error::other)?;
                    continue;
                }
                self.in_frame = false;
            }
            if self.source.fill_buf()?.is_empty() {
                return Ok(0);
            }
            match self.decoder.reset(&mut self.source) {
                Ok(()) => self.in_frame = true,
                Err(FrameDecoderError::ReadFrameHeaderError(ReadFrameHeaderError::SkipFrame {
                    length,
                    ..
                })) => {
                    let skipped = io::copy(
                        &mut (&mut self.source).take(u64::from(length)),
                        &mut io::sink(),
                    )?;
                    if skipped != u64::from(length) {
                        return Err(io::ErrorKind::UnexpectedEof.into());
                    }
                }
                Err(error) => return Err(io::Error::other(error)),
            }
        }
    }
}

/// Adds every byte read to the unpack's decompressed total, and refuses past its bound.
struct Counted<'t, R> {
    inner: R,
    total: &'t Cell<u64>,
    limit: u64,
    exceeded: &'t Cell<bool>,
}

impl<R: Read> Read for Counted<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buf)?;
        let total = self.total.get().saturating_add(len64(read));
        if total > self.limit {
            self.exceeded.set(true);
            return Err(io::Error::other("the layers decompress past their bound"));
        }
        self.total.set(total);
        Ok(read)
    }
}

/// Hashes every byte read.
struct Hashed<R> {
    inner: R,
    hasher: sha2::Sha256,
}

impl<R: Read> Read for Hashed<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buf)?;
        self.hasher.update(&buf[..read]);
        Ok(read)
    }
}
