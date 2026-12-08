//! Lowercase hexadecimal and full Git commit IDs.

use pandra_package::{decode_lower_hex, is_full_commit, to_lower_hex};

#[test]
fn a_full_commit_is_40_or_64_lowercase_hex_digits() {
    let sha1 = "0123456789abcdef0123456789abcdef01234567";
    let sha256 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    for (text, full) in [
        (sha1, true),
        (sha256, true),
        (&sha1[..39], false),
        (&format!("{sha1}8"), false),
        (&sha256[..63], false),
        (&format!("{sha256}0"), false),
        (&sha1.replace('a', "A"), false),
        (&sha1.replace('a', "g"), false),
    ] {
        assert_eq!(is_full_commit(text), full, "{text}");
    }
}

#[test]
fn hex_reads_back_what_it_writes() {
    let bytes = [0, 0x0f, 0xa0, 0xff];

    let text = to_lower_hex(&bytes);

    assert_eq!(text, "000fa0ff");
    assert_eq!(decode_lower_hex::<4>(&text), Some(bytes));
    assert_eq!(decode_lower_hex::<4>("000FA0FF"), None);
    assert_eq!(decode_lower_hex::<4>("000fa0f"), None);
}
