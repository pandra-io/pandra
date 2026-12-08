//! The bytes of the canonical archive, checked against values written by hand from specification section 8.

use pandra_package::FileMode::Regular;
use pandra_package::{FileMode, PackagePath, Tree};

/// The length of a tar block.
const BLOCK: usize = 512;

fn p(path: &str) -> PackagePath {
    PackagePath::try_new(path).expect("valid test path")
}

fn tree<'a>(files: impl IntoIterator<Item = (&'a str, &'a str, FileMode)>) -> Tree {
    let mut t = Tree::new();
    for (path, contents, mode) in files {
        t.insert_file(p(path), contents.as_bytes().to_vec(), mode)
            .expect("insert test file");
    }
    t
}

fn header(bytes: &[u8], n: usize) -> &[u8] {
    &bytes[n * BLOCK..(n + 1) * BLOCK]
}

fn is_zero(bytes: &[u8]) -> bool {
    bytes.iter().all(|&b| b == 0)
}

#[test]
fn empty_tree_is_two_zero_blocks() {
    assert_eq!(Tree::new().to_archive(), vec![0u8; 1024]);
}

#[test]
fn regular_file_header_fields() {
    let a = tree([("a.txt", "hi\n", Regular)]).to_archive();
    let h = header(&a, 0);
    assert_eq!(&h[0..6], b"a.txt\0");
    assert_eq!(&h[100..108], b"0000644\0"); // mode
    assert_eq!(&h[108..116], b"0000000\0"); // uid
    assert_eq!(&h[116..124], b"0000000\0"); // gid
    assert_eq!(&h[124..136], b"00000000003\0"); // size
    assert_eq!(&h[136..148], b"00000000000\0"); // mtime
    assert_eq!(h[156], b'0');
    assert!(is_zero(&h[157..257]), "linkname");
    assert_eq!(&h[257..263], b"ustar\0");
    assert_eq!(&h[263..265], b"00");
    assert!(is_zero(&h[265..329]), "uname, gname");
    assert_eq!(&h[329..337], b"0000000\0"); // devmajor
    assert_eq!(&h[337..345], b"0000000\0"); // devminor
    assert!(is_zero(&h[345..500]), "prefix never used");
    assert!(is_zero(&h[500..512]), "unused end of the header");
    // Seven octal digits and NUL (P2), a literal value checked independently.
    assert_eq!(&h[148..156], b"0010157\0");
    assert_eq!(&a[512..515], b"hi\n");
    assert!(is_zero(&a[515..1024]), "data padding");
    assert!(is_zero(&a[1024..]), "end of archive");
    assert_eq!(a.len(), 2048);
}

#[test]
fn data_is_padded_to_512_bytes() {
    for (len, padded) in [(0, 0), (1, 512), (512, 512), (513, 1024)] {
        let contents = "x".repeat(len);
        let a = tree([("f", contents.as_str(), Regular)]).to_archive();
        assert_eq!(&a[BLOCK..BLOCK + len], contents.as_bytes(), "{len} bytes");
        assert!(is_zero(&a[BLOCK + len..]), "{len} bytes: padding and end");
        assert_eq!(a.len(), BLOCK + padded + 1024, "{len} bytes");
    }
}

#[test]
fn digest_is_the_sha256_of_the_archive() {
    // Computed with Python's hashlib over the archive of section 8 assembled by hand: the headers
    // of `a/` and `a/b.txt`, the three bytes padded to a block, and two zero blocks.
    assert_eq!(
        tree([("a/b.txt", "hi\n", Regular)]).digest().to_string(),
        "sha256:dc34719dfa4cd8ab1c8c84cf1c894dab5e5b41d7975fe0efe8a1f4c9e20ad4dd"
    );
}
