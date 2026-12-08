//! A raw tar writer, written apart from the library's writer, so that tests can build archives
//! the library never writes: any order, type, mode, name, or header field.

/// The length of a tar block.
pub(crate) const BLOCK: usize = 512;

/// The length of the ustar `name` field; a longer stored name needs a PAX `path` record.
pub(crate) const NAME_LEN: usize = 100;

/// An archive entry with the header fields the canonical writer sets: the stored name (a
/// directory's ends with `/`), typeflag, mode, link name, and data.
#[derive(Debug, Clone)]
pub(crate) struct RawEntry {
    pub(crate) name: Vec<u8>,
    pub(crate) typeflag: u8,
    pub(crate) mode: u32,
    pub(crate) link: Vec<u8>,
    pub(crate) data: Vec<u8>,
}

/// Writes `headers` in the given order with the canonical header fields, each followed by its data
/// padded with zeros to whole blocks, and then the two zero blocks.
pub(crate) fn write_headers(headers: &[RawEntry]) -> Vec<u8> {
    let mut out = Vec::new();
    for header in headers {
        append(&mut out, header);
    }
    out.resize(out.len() + 2 * BLOCK, 0);
    out
}

/// Writes the checksum of the header block `header`: the sum of its bytes with the `chksum` field
/// counted as spaces.
pub(crate) fn seal(header: &mut [u8]) {
    header[148..156].fill(b' ');
    let sum: u32 = header.iter().map(|&b| u32::from(b)).sum();
    header[148..156].copy_from_slice(format!("{sum:07o}\0").as_bytes());
}

/// Appends the header of `entry`, with a name cut to the `name` field, and its data.
fn append(out: &mut Vec<u8>, entry: &RawEntry) {
    let mut header = [0_u8; BLOCK];
    let mut put = |at: usize, bytes: &[u8]| header[at..at + bytes.len()].copy_from_slice(bytes);
    put(0, &entry.name[..entry.name.len().min(NAME_LEN)]);
    put(100, format!("{:07o}\0", entry.mode).as_bytes());
    put(108, b"0000000\0"); // uid
    put(116, b"0000000\0"); // gid
    put(124, format!("{:011o}\0", entry.data.len()).as_bytes());
    put(136, b"00000000000\0"); // mtime
    put(156, &[entry.typeflag]);
    put(157, &entry.link);
    put(257, b"ustar\0");
    put(263, b"00");
    put(329, b"0000000\0"); // devmajor
    put(337, b"0000000\0"); // devminor
    seal(&mut header);
    out.extend_from_slice(&header);
    out.extend_from_slice(&entry.data);
    out.resize(out.len().next_multiple_of(BLOCK), 0);
}
