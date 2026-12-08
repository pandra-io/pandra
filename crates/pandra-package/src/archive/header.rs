//! The ustar headers of the canonical archive, with every field fixed by specification section 8.

use std::ops::Range;

use crate::archive::read::ArchiveError;

/// The length of a tar block: a header is one block, and data is padded to whole blocks.
pub(crate) const BLOCK_LEN: usize = 512;

/// The length of the ustar `name` field; a longer stored name needs a PAX `path` record.
pub(crate) const NAME_LEN: usize = 100;

/// The `name` field.
const NAME: Range<usize> = 0..NAME_LEN;
/// The `mode` field: seven octal digits and a NUL.
const MODE: Range<usize> = 100..108;
/// The `uid` field: seven octal digits and a NUL.
const UID: Range<usize> = 108..116;
/// The `gid` field: seven octal digits and a NUL.
const GID: Range<usize> = 116..124;
/// The `size` field: eleven octal digits and a NUL.
const SIZE: Range<usize> = 124..136;
/// The `mtime` field: eleven octal digits and a NUL.
const MTIME: Range<usize> = 136..148;
/// The `chksum` field: seven octal digits and a NUL.
const CHKSUM: Range<usize> = 148..156;
/// The `typeflag` byte.
const TYPEFLAG: usize = 156;
/// The `magic` field.
const MAGIC: Range<usize> = 257..263;
/// The `version` field.
const VERSION: Range<usize> = 263..265;
/// The `devmajor` field: seven octal digits and a NUL.
const DEVMAJOR: Range<usize> = 329..337;
/// The `devminor` field: seven octal digits and a NUL.
const DEVMINOR: Range<usize> = 337..345;

/// The ustar magic, with its terminating NUL.
const USTAR_MAGIC: &[u8] = b"ustar\0";
/// The ustar version that follows the magic.
const USTAR_VERSION: &[u8] = b"00";
/// The start of the magic that POSIX (`ustar\0`) and GNU (`ustar `) headers share.
const USTAR_FAMILY: &[u8] = b"ustar";

/// The entry types the canonical archive uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Typeflag {
    /// `0`: a regular file.
    Regular,
    /// `5`: a directory.
    Directory,
    /// `x`: a PAX extended header, which applies to the entry after it.
    PaxExtended,
}

impl Typeflag {
    /// Returns the byte stored in the `typeflag` field.
    fn byte(self) -> u8 {
        match self {
            Self::Regular => b'0',
            Self::Directory => b'5',
            Self::PaxExtended => b'x',
        }
    }

    /// Returns the type stored as `byte`, or `None` for a type the canonical archive never uses.
    pub(crate) fn from_byte(byte: u8) -> Option<Self> {
        [Self::Regular, Self::Directory, Self::PaxExtended]
            .into_iter()
            .find(|typeflag| typeflag.byte() == byte)
    }
}

/// The fields of a header that the reader interprets.
///
/// The reader relies on comparing the whole archive with its canonical rewrite for every other
/// byte, so these are only the fields it needs to find the entries.
#[derive(Debug)]
pub(crate) struct Fields<'a> {
    /// The `name` field up to its first NUL.
    pub(crate) name: &'a [u8],
    /// The `mode` field.
    pub(crate) mode: u64,
    /// The `size` field.
    pub(crate) size: u64,
    /// The `typeflag` byte.
    pub(crate) typeflag: u8,
}

/// Decodes the fields the reader needs from `header`, which starts at byte `offset`.
///
/// Any magic that starts with `ustar` is accepted, so that a header from another writer is read
/// and the comparison with the canonical archive reports what differs. Numeric fields must have
/// the form [`encode`] writes: octal digits followed by one NUL.
///
/// # Errors
///
/// Returns [`ArchiveError::NotUstar`] for a block that is not a ustar header, or whose `mode` or
/// `size` is not octal digits and a NUL, and [`ArchiveError::Checksum`] for a header whose
/// checksum does not match.
pub(crate) fn decode(header: &[u8; BLOCK_LEN], offset: usize) -> Result<Fields<'_>, ArchiveError> {
    if !header[MAGIC].starts_with(USTAR_FAMILY) {
        return Err(ArchiveError::NotUstar { offset });
    }
    if read_octal(&header[CHKSUM]) != Some(checksum(header)) {
        return Err(ArchiveError::Checksum { offset });
    }
    let (Some(mode), Some(size)) = (read_octal(&header[MODE]), read_octal(&header[SIZE])) else {
        return Err(ArchiveError::NotUstar { offset });
    };
    let name = &header[NAME];
    let name = name
        .iter()
        .position(|&b| b == 0)
        .map_or(name, |nul| &name[..nul]);
    Ok(Fields {
        name,
        mode,
        size,
        typeflag: header[TYPEFLAG],
    })
}

/// Encodes one header with the given `name`, `typeflag`, `mode`, and `size`.
///
/// The `name` field holds the first [`NAME_LEN`] bytes of `name`, zero-padded when shorter; a
/// longer name is cut there even inside a UTF-8 character, so it needs a PAX `path` record before
/// this header. Ownership, times, and device numbers are zero, user and group names and the prefix
/// are empty, and the checksum is the sum of the header's bytes with the `chksum` field counted as
/// eight spaces.
///
/// # Panics
///
/// When `mode` or `size` does not fit its field, which never happens: the writer passes fixed
/// modes and sizes of files that [`Tree::insert_file`](crate::Tree::insert_file) keeps within
/// [`MAX_FILE_BYTES`](crate::MAX_FILE_BYTES), the largest number the `size` field holds.
pub(crate) fn encode(name: &[u8], typeflag: Typeflag, mode: u64, size: u64) -> [u8; BLOCK_LEN] {
    let mut header = [0; BLOCK_LEN];
    let stored = &name[..name.len().min(NAME_LEN)];
    header[NAME][..stored.len()].copy_from_slice(stored);
    write_octal(&mut header[MODE], mode);
    write_octal(&mut header[SIZE], size);
    for zero in [UID, GID, MTIME, DEVMAJOR, DEVMINOR] {
        write_octal(&mut header[zero], 0);
    }
    header[TYPEFLAG] = typeflag.byte();
    header[MAGIC].copy_from_slice(USTAR_MAGIC);
    header[VERSION].copy_from_slice(USTAR_VERSION);
    let sum = checksum(&header);
    write_octal(&mut header[CHKSUM], sum);
    header
}

/// Sums the header's bytes with the `chksum` field counted as eight spaces, whatever it holds.
fn checksum(header: &[u8; BLOCK_LEN]) -> u64 {
    header
        .iter()
        .enumerate()
        .map(|(i, &b)| u64::from(if CHKSUM.contains(&i) { b' ' } else { b }))
        .sum()
}

/// Reads a field in the form [`write_octal`] writes, or returns `None` for any other bytes.
fn read_octal(field: &[u8]) -> Option<u64> {
    let (&0, digits) = field.split_last()? else {
        return None;
    };
    digits.iter().try_fold(0_u64, |value, &digit| {
        let digit = char::from(digit).to_digit(8)?;
        value.checked_mul(8)?.checked_add(u64::from(digit))
    })
}

/// Writes `value` as zero-padded octal digits followed by one NUL, filling `field`.
fn write_octal(field: &mut [u8], value: u64) {
    let (nul, digits) = field
        .split_last_mut()
        .expect("every numeric field has room for its NUL");
    let text = format!("{value:0width$o}", width = digits.len());
    assert!(
        text.len() == digits.len(),
        "{value} does not fit in {} octal digits",
        digits.len()
    );
    digits.copy_from_slice(text.as_bytes());
    *nul = 0;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MAX_FILE_BYTES;

    #[test]
    fn the_largest_file_fills_the_size_field() {
        let h = encode(b"f", Typeflag::Regular, 0o644, MAX_FILE_BYTES);
        assert_eq!(&h[SIZE], b"77777777777\0", "11 digits hold 8,589,934,591");
    }
}
