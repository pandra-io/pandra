//! The strict archive reader: the inverse of the writer, and a rejection for every other input.

use pandra_package::FileMode::{Executable, Regular};
use pandra_package::{ArchiveError, Limits, PackagePath, PaxProblem, Tree};

use crate::raw_tar;

use raw_tar::{BLOCK, RawEntry, seal, write_headers};

fn p(path: &str) -> PackagePath {
    PackagePath::try_new(path).expect("valid test path")
}

/// An entry with the mode its type has in a canonical archive.
fn entry(name: &[u8], typeflag: u8, data: &[u8]) -> RawEntry {
    RawEntry {
        name: name.to_vec(),
        typeflag,
        mode: if typeflag == b'5' { 0o755 } else { 0o644 },
        link: Vec::new(),
        data: data.to_vec(),
    }
}

#[test]
fn from_archive_inverts_to_archive() {
    let mut mixed = Tree::new();
    mixed
        .insert_file(p("a-b"), b"hi\n".to_vec(), Regular)
        .unwrap();
    mixed
        .insert_file(p("a/c.sh"), b"#!/bin/sh\n".to_vec(), Executable)
        .unwrap();
    mixed.insert_dir(p("empty")).unwrap();
    mixed.insert_file(p("none"), vec![], Regular).unwrap();
    mixed
        .insert_file(p("two-blocks"), vec![b'x'; 513], Regular)
        .unwrap();

    let mut long = Tree::new();
    long.insert_file(p(&"a".repeat(101)), b"a".to_vec(), Regular)
        .unwrap();
    // 100 bytes, and 101 with the directory's slash.
    long.insert_dir(p(&"b".repeat(100))).unwrap();
    // A two-byte character across byte 100.
    long.insert_file(p(&format!("{}\u{E9}", "d".repeat(99))), vec![], Regular)
        .unwrap();

    for (what, t) in [("empty", Tree::new()), ("mixed", mixed), ("long", long)] {
        let read = Tree::from_archive(&t.to_archive(), &Limits::default());
        assert_eq!(read.expect(what), t, "{what}");
    }
}

/// Whether an error is the one a row expects.
type Check = fn(&ArchiveError) -> bool;

/// A row of `rejects_what_the_parser_refuses`: what it is, the archive, and the expected error.
type Row = (&'static str, Vec<u8>, Check);

/// Archives rejected while their headers are parsed.
fn refused_headers() -> Vec<Row> {
    let mut not_ustar = write_headers(&[entry(b"a", b'0', b"")]);
    not_ustar[257..265].fill(0); // a pre-POSIX header, with a correct checksum
    seal(&mut not_ustar[..BLOCK]);
    let mut bad_size = write_headers(&[entry(b"a", b'0', b""), entry(b"b", b'0', b"")]);
    // Ends in a space, not a NUL.
    bad_size[BLOCK + 124..BLOCK + 136].copy_from_slice(b"00000000000 ");
    seal(&mut bad_size[BLOCK..2 * BLOCK]);
    let pax_path = format!("111 path={}\n", "b".repeat(101));
    let mut truncated = write_headers(&[entry(b"f", b'0', b"abc")]);
    truncated.truncate(BLOCK + 1);

    vec![
        ("a header without the ustar magic", not_ustar, |e| {
            matches!(e, ArchiveError::NotUstar { offset: 0 })
        }),
        (
            "a size field that is not octal digits and a NUL, with a correct checksum",
            bad_size,
            |e| matches!(e, ArchiveError::NotUstar { offset: 512 }),
        ),
        (
            "a PAX header as the last entry",
            write_headers(&[
                entry(b"a", b'0', b""),
                entry(b"PaxHeader", b'x', pax_path.as_bytes()),
            ]),
            |e| {
                matches!(
                    e,
                    ArchiveError::Pax {
                        offset: 512,
                        reason: PaxProblem::NoEntryFollows
                    }
                )
            },
        ),
        ("truncated input", truncated, |e| {
            matches!(e, ArchiveError::Truncated)
        }),
    ]
}

/// Archives rejected when an entry goes into the tree.
fn refused_entries() -> Vec<Row> {
    let long_dir = "d".repeat(101);
    let long_dir_record = format!("111 path={long_dir}\n");

    vec![
        (
            // Reported where the entry starts, at its PAX header.
            "a directory stored without its slash",
            write_headers(&[
                entry(b"a", b'0', b""),
                entry(b"PaxHeader", b'x', long_dir_record.as_bytes()),
                entry(long_dir.as_bytes(), b'5', b""),
            ]),
            |e| matches!(e, ArchiveError::NotCanonical { offset: 512 }),
        ),
        (
            // Rejected at the entry, before the link after it is read, so a hostile archive cannot
            // make the reader create directories it does not list.
            "an entry before its directory",
            write_headers(&[entry(b"d/f", b'0', b""), entry(b"link", b'2', b"")]),
            |e| matches!(e, ArchiveError::NotCanonical { offset: 0 }),
        ),
    ]
}

#[test]
fn rejects_what_the_parser_refuses() {
    for (what, bytes, check) in refused_headers().into_iter().chain(refused_entries()) {
        let err = Tree::from_archive(&bytes, &Limits::default()).expect_err(what);
        assert!(check(&err), "{what}: {err:?}");
    }
}

#[test]
fn rejects_a_valid_tar_from_another_writer() {
    // The tree {d/, d/f} in GNU format, as the `tar` crate writes it with zero ids and times: the
    // canonical fields, except the GNU magic and version (`ustar  \0`) and empty device numbers.
    let mut gnu = write_headers(&[entry(b"d/", b'5', b""), entry(b"d/f", b'0', b"hi\n")]);
    for header in gnu.as_chunks_mut::<BLOCK>().0.iter_mut().take(2) {
        header[257..265].copy_from_slice(b"ustar  \0");
        header[329..345].fill(0);
        seal(header);
    }

    // The first difference is the directory's checksum, 0007430 here and 0006130 in the GNU
    // header, whose magic, version, and empty device numbers add up differently.
    let err = Tree::from_archive(&gnu, &Limits::default()).expect_err("GNU tar");
    assert!(
        matches!(err, ArchiveError::NotCanonical { offset: 151 }),
        "{err:?}"
    );
}

/// Whether a read has the outcome a row expects.
type Outcome = fn(&Result<Tree, ArchiveError>) -> bool;

#[test]
fn enforces_limits() {
    let mut t = Tree::new();
    t.insert_file(p("f"), b"abc".to_vec(), Regular).unwrap();
    t.insert_file(p(&"l".repeat(101)), vec![], Regular).unwrap();
    let a = t.to_archive();
    let len = u64::try_from(a.len()).unwrap();

    let rows: [(&str, Limits, Outcome); 4] = [
        (
            "one entry fewer than the archive has",
            Limits {
                max_entries: 1,
                ..Limits::default()
            },
            |r| matches!(r, Err(ArchiveError::TooManyEntries)),
        ),
        (
            "as many entries as the archive has, its PAX header not counted",
            Limits {
                max_entries: 2,
                ..Limits::default()
            },
            Result::is_ok,
        ),
        (
            "one byte less than the archive, headers and padding included",
            Limits {
                max_bytes: len - 1,
                ..Limits::default()
            },
            |r| matches!(r, Err(ArchiveError::TooLarge { .. })),
        ),
        (
            "exactly the archive's length",
            Limits {
                max_bytes: len,
                ..Limits::default()
            },
            Result::is_ok,
        ),
    ];

    for (what, limits, check) in rows {
        let read = Tree::from_archive(&a, &limits);
        assert!(check(&read), "{what}: {read:?}");
    }
}

#[test]
fn never_panics_on_corrupted_input() {
    let mut t = Tree::new();
    t.insert_dir(p("d")).unwrap();
    t.insert_file(p(&format!("d/{}", "f".repeat(100))), b"x".to_vec(), Regular)
        .unwrap();
    let a = t.to_archive();
    // The directory's header, the PAX header and its record, the file's header and its data,
    // and the two end blocks.
    assert_eq!(a.len(), 7 * BLOCK);
    let contents = 4 * BLOCK;

    // Every byte but the file's contents is fixed by the format, so only changing that byte
    // gives another valid archive.
    for i in 0..a.len() {
        let mut changed = a.clone();
        changed[i] ^= 0xFF;
        let read = Tree::from_archive(&changed, &Limits::default());
        assert_eq!(read.is_ok(), i == contents, "byte {i}: {read:?}");
    }
    for len in 0..a.len() {
        let read = Tree::from_archive(&a[..len], &Limits::default());
        assert!(read.is_err(), "{len} bytes: {read:?}");
    }
}
