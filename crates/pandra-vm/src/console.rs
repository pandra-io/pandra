//! The bounded tail of what the guest writes to its console.

/// The most of the console's output kept in memory; nothing of it reaches the host's disk.
pub const CONSOLE_TAIL_BYTES: usize = 64 * 1024;

/// The last [`CONSOLE_TAIL_BYTES`] the guest wrote to its console.
#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Default)]
pub(crate) struct ConsoleTail {
    bytes: std::collections::VecDeque<u8>,
}

#[cfg(any(target_os = "macos", test))]
impl ConsoleTail {
    /// Appends `bytes`, dropping the oldest bytes past [`CONSOLE_TAIL_BYTES`].
    pub(crate) fn push(&mut self, bytes: &[u8]) {
        let kept = &bytes[bytes.len().saturating_sub(CONSOLE_TAIL_BYTES)..];
        let overflow = (self.bytes.len() + kept.len()).saturating_sub(CONSOLE_TAIL_BYTES);
        self.bytes.drain(..overflow);
        self.bytes.extend(kept);
    }

    /// The tail as one buffer.
    pub(crate) fn to_bytes(&self) -> Vec<u8> {
        self.bytes.iter().copied().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_is_bounded() {
        let mut tail = ConsoleTail::default();
        tail.push(&vec![b'a'; CONSOLE_TAIL_BYTES]);
        tail.push(b"b");
        let bytes = tail.to_bytes();
        assert_eq!(bytes.len(), CONSOLE_TAIL_BYTES, "64 KiB of a then b");
        assert_eq!(bytes.last(), Some(&b'b'), "the newest byte is kept");
        assert!(
            bytes[..CONSOLE_TAIL_BYTES - 1]
                .iter()
                .all(|byte| *byte == b'a'),
            "the oldest a is dropped"
        );

        let mut tail = ConsoleTail::default();
        let mut big = vec![b'c'; 200 * 1024];
        big[200 * 1024 - CONSOLE_TAIL_BYTES] = b'd';
        tail.push(&big);
        let bytes = tail.to_bytes();
        assert_eq!(bytes.len(), CONSOLE_TAIL_BYTES, "one push of 200 KiB");
        assert_eq!(bytes.first(), Some(&b'd'), "the last 64 KiB of it");
    }
}
