//! Lowercase hexadecimal, as Pandra writes digests, IDs, and Git commits.

use std::fmt::Write as _;

/// `bytes` as lowercase hexadecimal, two digits a byte.
pub fn to_lower_hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut text, byte| {
            write!(text, "{byte:02x}").expect("writing to a String cannot fail");
            text
        })
}

/// Whether `text` is exactly `len` lowercase hexadecimal digits.
pub fn is_lower_hex(text: &str, len: usize) -> bool {
    text.len() == len && text.bytes().all(|byte| nibble(byte).is_some())
}

/// The `N` bytes that `text`, exactly `2 * N` lowercase hexadecimal digits, spells; `None` for any
/// other text.
pub fn decode_lower_hex<const N: usize>(text: &str) -> Option<[u8; N]> {
    if text.len() != 2 * N {
        return None;
    }
    let mut bytes = [0; N];
    for (byte, [high, low]) in bytes.iter_mut().zip(text.as_bytes().as_chunks::<2>().0) {
        *byte = nibble(*high)? << 4 | nibble(*low)?;
    }
    Some(bytes)
}

/// Whether `text` is a full Git commit: 40 (SHA-1) or 64 (SHA-256) lowercase hexadecimal digits.
pub fn is_full_commit(text: &str) -> bool {
    is_lower_hex(text, 40) || is_lower_hex(text, 64)
}

/// The value of one lowercase hexadecimal digit.
fn nibble(digit: u8) -> Option<u8> {
    match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        _ => None,
    }
}
