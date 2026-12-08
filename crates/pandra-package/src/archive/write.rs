//! The canonical archive writer: the one byte sequence specification section 8 allows for a tree.

use sha2::Digest as _;

use crate::archive::header::{self, BLOCK_LEN, NAME_LEN, Typeflag};
use crate::tree::{FileMode, Node, Tree};

/// The mode of directories and of executable files.
const MODE_EXECUTABLE: u64 = 0o755;
/// The mode of files that are not executable, and of PAX headers.
const MODE_REGULAR: u64 = 0o644;
/// The `name` of every PAX extended header.
const PAX_NAME: &[u8] = b"PaxHeader";
/// The keyword part of a PAX `path` record, between the length and the value.
pub(crate) const PAX_PATH_KEY: &[u8] = b" path=";
/// The end of the archive: two zero blocks.
const END_LEN: usize = 2 * BLOCK_LEN;

/// Where the archive's bytes go: memory, or a hasher that never holds them all.
pub(crate) trait Sink {
    /// Takes the next bytes of the archive.
    fn put(&mut self, bytes: &[u8]);
}

impl Sink for Vec<u8> {
    fn put(&mut self, bytes: &[u8]) {
        self.extend_from_slice(bytes);
    }
}

impl Sink for sha2::Sha256 {
    fn put(&mut self, bytes: &[u8]) {
        self.update(bytes);
    }
}

/// Writes `tree` as its canonical archive to `out`.
pub(crate) fn write(tree: &Tree, out: &mut impl Sink) {
    let mut entries: Vec<(String, &Node)> = tree
        .iter()
        .map(|(path, node)| match node {
            Node::Directory => (format!("{path}/"), node),
            Node::File(_) => (path.to_string(), node),
        })
        .collect();
    // The tree orders paths without the trailing `/`, which puts `a` before `a-b`; the archive
    // orders stored names, where `a-b` comes before `a/`.
    entries.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));

    for (name, node) in &entries {
        write_entry(out, name.as_bytes(), node);
    }
    out.put(&[0; END_LEN]);
}

/// Appends one entry under its stored `name`, preceded by a PAX header when the name is too long.
fn write_entry(out: &mut impl Sink, name: &[u8], node: &Node) {
    if name.len() > NAME_LEN {
        append(
            out,
            PAX_NAME,
            Typeflag::PaxExtended,
            MODE_REGULAR,
            &pax_path_record(name),
        );
    }
    match node {
        Node::Directory => append(out, name, Typeflag::Directory, MODE_EXECUTABLE, &[]),
        Node::File(file) => {
            let mode = match file.mode() {
                FileMode::Regular => MODE_REGULAR,
                FileMode::Executable => MODE_EXECUTABLE,
            };
            append(out, name, Typeflag::Regular, mode, file.contents());
        }
    }
}

/// Appends one header and `data`, zero-padded to the next block boundary.
fn append(out: &mut impl Sink, name: &[u8], typeflag: Typeflag, mode: u64, data: &[u8]) {
    let size = u64::try_from(data.len()).expect("a usize length fits in u64");
    out.put(&header::encode(name, typeflag, mode, size));
    out.put(data);
    out.put(&[0; BLOCK_LEN][..data.len().next_multiple_of(BLOCK_LEN) - data.len()]);
}

/// Builds the PAX record `<length> path=<name>\n`, where `<length>` is the smallest decimal number
/// that equals the byte length of the whole record, its own digits included.
fn pax_path_record(name: &[u8]) -> Vec<u8> {
    let rest = PAX_PATH_KEY.len() + name.len() + 1;
    // Counting the length's own digits can carry the total past a power of ten (996 bytes plus
    // three digits is 999, but 997 plus three is 1000), so the first digit count that agrees with
    // the total it produces gives the smallest length.
    let mut digits = 1;
    while (rest + digits).to_string().len() != digits {
        digits += 1;
    }
    let mut record = (rest + digits).to_string().into_bytes();
    record.reserve(rest);
    record.extend_from_slice(PAX_PATH_KEY);
    record.extend_from_slice(name);
    record.push(b'\n');
    record
}
