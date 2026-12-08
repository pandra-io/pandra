//! The strict archive reader: it accepts exactly the bytes the canonical writer produces.
//!
//! Archives come from registries and from other people, so every length read from a header is
//! checked against the remaining input before anything is sliced or copied. The archive's length
//! is checked against the byte limit before parsing starts, and the entry count before each
//! entry's contents are copied.

use std::str;

use crate::archive::header::{self, BLOCK_LEN, Fields, Typeflag};
use crate::archive::write::PAX_PATH_KEY;
use crate::display::Untrusted;
use crate::path::PackagePath;
use crate::tree::{FileMode, Tree, TreeError};

/// The default [`Limits::max_entries`].
///
/// Agents are small text, so ten thousand files and directories leave ample room while bounding
/// the memory a hostile archive can claim; raising it only allows larger packages.
pub const MAX_ENTRIES: usize = 10_000;

/// The default [`Limits::max_bytes`]: 128 MiB.
///
/// Agents are small text, so this leaves ample room while bounding the memory a hostile archive
/// can claim; raising it only allows larger packages.
pub const MAX_BYTES: u64 = 128 * 1024 * 1024;

/// What is wrong with a PAX extended header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PaxProblem {
    /// Its data is not the one record the canonical archive writes.
    #[error("does not hold exactly one path record")]
    NotOnePathRecord,
    /// It is not followed by the file or directory it applies to.
    #[error("is not followed by a file or directory")]
    NoEntryFollows,
}

/// Bounds on an archive read from an untrusted source.
///
/// JSON documents read on their own, such as an OCI manifest, are limited separately by
/// [`MAX_JSON_BYTES`](crate::MAX_JSON_BYTES).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// The most entries, files and directories together; PAX headers are not entries.
    pub max_entries: usize,
    /// The most bytes of the whole archive, headers and padding included.
    pub max_bytes: u64,
}

impl Default for Limits {
    /// Returns [`MAX_ENTRIES`] and [`MAX_BYTES`].
    fn default() -> Self {
        Self {
            max_entries: MAX_ENTRIES,
            max_bytes: MAX_BYTES,
        }
    }
}

/// Why an archive was rejected.
#[derive(Debug, thiserror::Error)]
pub enum ArchiveError {
    /// The input ends inside a header, an entry's data, or its padding, or where a header or the
    /// first end block belongs.
    #[error("archive is truncated")]
    Truncated,
    /// A header's checksum does not match its bytes.
    #[error("header at byte {offset} has a bad checksum")]
    Checksum {
        /// The offset of the header in the archive.
        offset: usize,
    },
    /// A block where a header belongs is not a ustar header.
    #[error("block at byte {offset} is not a ustar header")]
    NotUstar {
        /// The offset of the block in the archive.
        offset: usize,
    },
    /// An entry is neither a regular file nor a directory, such as a link or a GNU long name.
    #[error(
        "\"{}\" has tar entry type '{}' ({}), which a package cannot contain",
        Untrusted(.path),
        Untrusted(char::from(*typeflag)),
        entry_kind(*typeflag)
    )]
    EntryType {
        /// The entry's name, with bytes that are not UTF-8 replaced.
        path: String,
        /// The entry's `typeflag` byte.
        typeflag: u8,
    },
    /// A PAX extended header is not one `path` record followed by the entry it names.
    #[error("PAX header at byte {offset} {reason}")]
    Pax {
        /// The offset of the PAX header in the archive.
        offset: usize,
        /// What is wrong with it.
        reason: PaxProblem,
    },
    /// The archive has more entries than [`Limits::max_entries`].
    #[error("archive has more entries than the limit allows")]
    TooManyEntries,
    /// The archive is longer than [`Limits::max_bytes`].
    #[error("archive is {len} bytes, more than the {max} the limit allows")]
    TooLarge {
        /// The size of the archive.
        len: u64,
        /// The most bytes allowed, [`Limits::max_bytes`].
        max: u64,
    },
    /// The archive differs from the canonical archive of the tree it describes.
    #[error("archive differs from its canonical form at byte {offset}")]
    NotCanonical {
        /// The first byte that differs from the canonical archive, or the start of an entry that
        /// cannot be where it is: a directory stored without its trailing `/`, or an entry before
        /// its directory.
        offset: usize,
    },
    /// An entry's path is not a valid package path, or collides with another entry.
    #[error(transparent)]
    Tree(#[from] TreeError),
}

/// Reads `bytes` as the canonical archive of a tree.
///
/// Entries go into the tree as they are parsed, and the tree's canonical archive must then equal
/// `bytes`. That final comparison checks every byte the parser does not interpret: order,
/// padding, field values, and what follows the first zero block.
pub(crate) fn read(bytes: &[u8], limits: &Limits) -> Result<Tree, ArchiveError> {
    let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    if len > limits.max_bytes {
        return Err(ArchiveError::TooLarge {
            len,
            max: limits.max_bytes,
        });
    }
    let mut cursor = Cursor {
        rest: bytes,
        offset: 0,
    };
    let mut tree = Tree::new();
    let mut entries = 0_usize;
    while let Some(entry) = cursor.next_entry()? {
        let header = &entry.header;
        let not_canonical = || ArchiveError::NotCanonical {
            offset: entry.start,
        };
        let Some(kind @ (Typeflag::Regular | Typeflag::Directory)) = header.typeflag() else {
            return Err(ArchiveError::EntryType {
                path: String::from_utf8_lossy(entry.name).into_owned(),
                typeflag: header.fields.typeflag,
            });
        };
        entries += 1;
        if entries > limits.max_entries {
            return Err(ArchiveError::TooManyEntries);
        }
        let name = if kind == Typeflag::Directory {
            // Without its `/` the canonical name is one byte longer and could need a PAX header
            // the input lacks; rejecting it here keeps the rewrite no longer than the input.
            entry.name.strip_suffix(b"/").ok_or_else(not_canonical)?
        } else {
            entry.name
        };
        let path = to_path(name)?;
        // Inserting a directory that exists is a no-op, so a repeated entry is caught here.
        if tree.contains(&path) {
            return Err(TreeError::Duplicate {
                path: path.to_string(),
            }
            .into());
        }
        // The canonical archive lists every directory before its contents. Requiring that here,
        // rather than leaving it to the final comparison, means an insert never creates
        // directories the archive does not list: the tree stays within the entry limit, and a
        // deep path cannot make the insert allocate the path of every missing ancestor.
        if path.parent().is_some_and(|parent| !tree.contains(&parent)) {
            return Err(not_canonical());
        }
        if kind == Typeflag::Directory {
            tree.insert_dir(path)?;
        } else {
            let mode = FileMode::from_permissions(header.fields.mode);
            tree.insert_file(path, header.data.to_vec(), mode)?;
        }
    }
    let canonical = tree.to_archive();
    if canonical != bytes {
        return Err(ArchiveError::NotCanonical {
            offset: first_difference(bytes, &canonical),
        });
    }
    Ok(tree)
}

/// Returns the offset of the first byte where `a` and `b` differ: the length of the shorter one
/// when it is a prefix of the other. The caller guarantees the inputs differ; for equal inputs
/// the result is their length, which is not an offset of a difference.
fn first_difference(a: &[u8], b: &[u8]) -> usize {
    a.iter()
        .zip(b)
        .position(|(x, y)| x != y)
        .unwrap_or_else(|| a.len().min(b.len()))
}

/// Names the kind of tar entry that `typeflag` stands for, for the types tar tools commonly write.
fn entry_kind(typeflag: u8) -> &'static str {
    match typeflag {
        b'1' => "hard link",
        b'2' => "symbolic link",
        b'3' => "character device",
        b'4' => "block device",
        b'6' => "fifo",
        b'x' => "PAX header",
        b'K' => "GNU long link name",
        b'L' => "GNU long name",
        _ => "unknown",
    }
}

/// The unread part of the archive and its offset in the whole.
struct Cursor<'a> {
    rest: &'a [u8],
    offset: usize,
}

/// An entry: where it starts (at its PAX header when it has one), its stored name, and its header.
struct Entry<'a> {
    start: usize,
    name: &'a [u8],
    header: Header<'a>,
}

/// A header, where it starts, and the data that follows it.
struct Header<'a> {
    offset: usize,
    fields: Fields<'a>,
    data: &'a [u8],
}

impl Header<'_> {
    /// Returns the entry type, or `None` for one the canonical archive never uses.
    fn typeflag(&self) -> Option<Typeflag> {
        Typeflag::from_byte(self.fields.typeflag)
    }
}

impl<'a> Cursor<'a> {
    /// Reads the next entry, whose stored name a PAX header before it may set, or returns `None`
    /// at the end of the archive.
    fn next_entry(&mut self) -> Result<Option<Entry<'a>>, ArchiveError> {
        let Some(header) = self.next_header()? else {
            return Ok(None);
        };
        let start = header.offset;
        if header.typeflag() != Some(Typeflag::PaxExtended) {
            return Ok(Some(Entry {
                start,
                name: header.fields.name,
                header,
            }));
        }
        let pax = |reason| ArchiveError::Pax {
            offset: header.offset,
            reason,
        };
        let path = pax_path(header.data).ok_or_else(|| pax(PaxProblem::NotOnePathRecord))?;
        match self.next_header()? {
            Some(entry) if entry.typeflag() != Some(Typeflag::PaxExtended) => Ok(Some(Entry {
                start,
                name: path,
                header: entry,
            })),
            _ => Err(pax(PaxProblem::NoEntryFollows)),
        }
    }

    /// Reads the next header and its data, or returns `None` at the zero block that ends the archive.
    fn next_header(&mut self) -> Result<Option<Header<'a>>, ArchiveError> {
        let offset = self.offset;
        let (block, rest) = self
            .rest
            .split_first_chunk::<BLOCK_LEN>()
            .ok_or(ArchiveError::Truncated)?;
        if block.iter().all(|&b| b == 0) {
            return Ok(None);
        }
        let fields = header::decode(block, offset)?;
        self.rest = rest;
        self.offset += BLOCK_LEN;
        // A size beyond the address space is beyond the input too.
        let size = usize::try_from(fields.size).map_err(|_| ArchiveError::Truncated)?;
        let data = self.take(size)?;
        self.take((BLOCK_LEN - size % BLOCK_LEN) % BLOCK_LEN)?;
        Ok(Some(Header {
            offset,
            fields,
            data,
        }))
    }

    /// Takes the next `len` bytes.
    fn take(&mut self, len: usize) -> Result<&'a [u8], ArchiveError> {
        let (taken, rest) = self
            .rest
            .split_at_checked(len)
            .ok_or(ArchiveError::Truncated)?;
        self.rest = rest;
        // `len` bytes were in the input, so the offset stays within its length.
        self.offset += len;
        Ok(taken)
    }
}

/// Returns the path in a PAX header's data, which must be exactly one record
/// `<length> path=<path>\n` whose length is that of the data.
///
/// A length with more digits than needed, which the canonical writer never produces, is left to
/// the final comparison.
fn pax_path(data: &[u8]) -> Option<&[u8]> {
    let mut prefix = data.len().to_string().into_bytes();
    prefix.extend_from_slice(PAX_PATH_KEY);
    data.strip_prefix(prefix.as_slice())?.strip_suffix(b"\n")
}

/// Converts a stored name, without a directory's trailing `/`, to a package path.
fn to_path(name: &[u8]) -> Result<PackagePath, TreeError> {
    let name = str::from_utf8(name).map_err(|_| TreeError::NonUtf8Name {
        parent: String::new(),
        name: String::from_utf8_lossy(name).into_owned(),
    })?;
    Ok(PackagePath::try_new(name)?)
}
