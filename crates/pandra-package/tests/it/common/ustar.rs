//! A minimal ustar reader, written apart from the library's reader, so that archives the library
//! writes are listed by code that shares nothing with it.

/// The length of a tar block.
const BLOCK: usize = 512;

/// One entry of an archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    /// The stored name, from the PAX `path` record before the entry when there is one.
    pub(crate) name: Vec<u8>,
    /// The typeflag, such as `b'0'` for a regular file and `b'5'` for a directory.
    pub(crate) typeflag: u8,
    /// The value of the `mode` field.
    pub(crate) mode: u32,
    /// The data, without its padding.
    pub(crate) data: Vec<u8>,
}

/// Lists the entries of `archive` up to its first zero block, applying PAX `path` records.
///
/// # Panics
///
/// When a header, its data, or a PAX record is cut short or malformed.
pub(crate) fn entries(archive: &[u8]) -> Vec<Entry> {
    let mut entries = Vec::new();
    let mut pax_path = None;
    let mut at = 0;
    loop {
        let header = archive.get(at..at + BLOCK).expect("a header block");
        if header.iter().all(|&b| b == 0) {
            return entries;
        }
        let size = octal(&header[124..136]);
        let data = archive
            .get(at + BLOCK..at + BLOCK + size)
            .expect("the entry's data")
            .to_vec();
        at += BLOCK + size.next_multiple_of(BLOCK);
        let typeflag = header[156];
        if typeflag == b'x' {
            pax_path = Some(path_record(&data));
            continue;
        }
        let name = pax_path.take().unwrap_or_else(|| {
            let field = &header[..100];
            field.split(|&b| b == 0).next().unwrap_or(field).to_vec()
        });
        let mode = u32::try_from(octal(&header[100..108])).expect("a mode fits in 32 bits");
        entries.push(Entry {
            name,
            typeflag,
            mode,
            data,
        });
    }
}

/// Reads an octal number field, which ends at a NUL or a space.
fn octal(field: &[u8]) -> usize {
    field
        .iter()
        .take_while(|&&b| b != 0 && b != b' ')
        .fold(0, |value, &digit| {
            assert!(
                (b'0'..=b'7').contains(&digit),
                "{digit} is not an octal digit"
            );
            value * 8 + usize::from(digit - b'0')
        })
}

/// Returns the value of the `path` record among PAX records `<length> <key>=<value>\n`.
fn path_record(mut records: &[u8]) -> Vec<u8> {
    let mut path = None;
    while !records.is_empty() {
        let space = records
            .iter()
            .position(|&b| b == b' ')
            .expect("a record starts with its length");
        let length: usize = std::str::from_utf8(&records[..space])
            .ok()
            .and_then(|length| length.parse().ok())
            .expect("a record length is decimal");
        let (record, rest) = records.split_at(length);
        let body = record
            .strip_suffix(b"\n")
            .expect("a record ends with a newline");
        if let Some(value) = body[space + 1..].strip_prefix(b"path=") {
            path = Some(value.to_vec());
        }
        records = rest;
    }
    path.expect("a PAX header with a path record")
}
