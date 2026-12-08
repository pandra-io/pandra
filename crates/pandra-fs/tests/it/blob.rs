//! Content-addressed blob directories: only bytes that match their name come back.

use std::fs;

use pandra_fs::BlobDir;
use pandra_test_support::TempDir;

/// SHA-256 of `abc`, from FIPS 180-2's example.
const ABC: [u8; 32] = [
    0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d, 0xae, 0x22, 0x23,
    0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10, 0xff, 0x61, 0xf2, 0x00, 0x15, 0xad,
];
const ABC_HEX: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

#[test]
fn blob_dir_keeps_only_matching_contents() {
    let temp = TempDir::new();
    let blobs = BlobDir::new(temp.path().join("blobs/sha256"));
    assert_eq!(
        blobs.get(&[0; 32], 3).expect("read a missing blob"),
        None,
        "nothing stored and no directory yet"
    );

    assert_eq!(blobs.put(b"abc").expect("store"), ABC);
    assert_eq!(blobs.get(&ABC, 3).expect("read"), Some(b"abc".to_vec()));

    let file = blobs.dir().join(ABC_HEX);
    fs::write(&file, b"abd").expect("tamper with the blob");
    assert_eq!(
        blobs.get(&ABC, 3).expect("read"),
        None,
        "a mismatch is absent"
    );
    assert!(!file.exists(), "a mismatching file is removed");

    let four = blobs.put(b"abcd").expect("store");
    assert_eq!(blobs.get(&four, 3).expect("read"), None, "over the limit");
    assert_eq!(
        blobs.get(&four, 4).expect("read"),
        Some(b"abcd".to_vec()),
        "a file over one caller's limit is kept for another"
    );
}
