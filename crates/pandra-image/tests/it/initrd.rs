//! The initial RAM disk's bytes, read back with a `newc` walker of the test's own.

use std::fs;
use std::path::Path;

use pandra_image::{ImageError, write_initrd};
use pandra_test_support::TempDir;

/// One member: its name, mode, device numbers, and data.
type Member = (String, u32, u32, u32, Vec<u8>);

fn field(header: &[u8], index: usize) -> u32 {
    let start = 6 + index * 8;
    let text = std::str::from_utf8(&header[start..start + 8]).expect("hexadecimal digits");
    u32::from_str_radix(text, 16).expect("a hexadecimal field")
}

/// Every member up to and including the trailer.
fn walk(archive: &[u8]) -> Vec<Member> {
    let mut members = Vec::new();
    let mut at = 0;
    loop {
        let header = &archive[at..at + 110];
        assert_eq!(&header[..6], b"070701", "the newc magic at {at}");
        let (mode, size, rdev_major, rdev_minor, name_size) = (
            field(header, 1),
            field(header, 6),
            field(header, 9),
            field(header, 10),
            field(header, 11),
        );
        let name_end = at + 110 + usize::try_from(name_size).expect("fits");
        let name = String::from_utf8(archive[at + 110..name_end - 1].to_vec()).expect("a name");
        assert_eq!(archive[name_end - 1], 0, "{name}: the name ends in NUL");
        let data_start = name_end.next_multiple_of(4);
        let data_end = data_start + usize::try_from(size).expect("fits");
        let data = archive[data_start..data_end].to_vec();
        at = data_end.next_multiple_of(4);
        let trailer = name == "TRAILER!!!";
        members.push((name, mode, rdev_major, rdev_minor, data));
        if trailer {
            return members;
        }
    }
}

fn initrd(binary: &[u8]) -> Vec<u8> {
    let dir = TempDir::new();
    let guest = dir.path().join("pandra");
    fs::write(&guest, binary).expect("write the binary");
    let to = dir.path().join("initrd");
    write_initrd(&guest, &to).expect("the initrd");
    fs::read(&to).expect("read the initrd")
}

#[test]
fn members() {
    let archive = initrd(b"hello");
    let member = |name: &str, mode, major, minor, data: &[u8]| {
        (name.to_owned(), mode, major, minor, data.to_vec())
    };
    assert_eq!(
        walk(&archive),
        [
            member("dev", 0o40755, 0, 0, b""),
            member("dev/console", 0o20600, 5, 1, b""),
            member("dev/null", 0o20666, 1, 3, b""),
            member("init", 0o100_755, 0, 0, b"hello"),
            member("TRAILER!!!", 0, 0, 0, b""),
        ]
    );
    assert_eq!(archive.len() % 512, 0, "padded to 512 bytes");
}

#[test]
fn header_bytes() {
    let archive = initrd(b"hello");
    let expected = concat!(
        "070701", "00000001", "000041ED", "00000000", "00000000", "00000002", "00000000",
        "00000000", "00000000", "00000000", "00000000", "00000000", "00000004", "00000000",
    );
    assert_eq!(
        std::str::from_utf8(&archive[..110]).expect("ASCII"),
        expected
    );
}

#[test]
fn padding() {
    for binary in [&b"1"[..], b"12", b"123", b"1234"] {
        let members = walk(&initrd(binary));
        assert_eq!(members[3].4, binary, "{binary:?}");
        assert_eq!(members[4].0, "TRAILER!!!", "{binary:?}");
    }
}

#[test]
fn missing_binary() {
    let dir = TempDir::new();
    let to = dir.path().join("initrd");
    let result = write_initrd(Path::new("/nonexistent/pandra"), &to);
    assert!(matches!(result, Err(ImageError::Io { .. })), "{result:?}");
    assert!(!to.exists(), "no file is left");
}

#[test]
fn a_binary_of_4_gib_is_refused() {
    let dir = TempDir::new();
    let guest = dir.path().join("pandra");
    let file = fs::File::create(&guest).expect("create the binary");
    // Sparse: no data is written.
    file.set_len(4 << 30).expect("size the binary");
    let to = dir.path().join("initrd");
    let result = write_initrd(&guest, &to);
    assert!(
        matches!(&result, Err(ImageError::Io { source, .. }) if source.kind() == std::io::ErrorKind::InvalidInput),
        "{result:?}"
    );
    assert!(!to.exists(), "no file is left");
}
