//! Lines and columns of positions in a project file, for messages that point at a key or value.

use std::fmt;

/// A position in a text file: a 1-based line and a 1-based column counted in characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Location {
    /// The line, from 1.
    pub line: u32,
    /// The column, from 1, in Unicode scalar values.
    pub column: u32,
}

impl Location {
    /// The beginning of a file.
    pub const START: Self = Self { line: 1, column: 1 };

    /// Returns the location after `bytes`, which follow this location.
    fn advance(mut self, bytes: &[u8]) -> Self {
        for &byte in bytes {
            if byte == b'\n' {
                self.line = self.line.saturating_add(1);
                self.column = 1;
            } else if !is_continuation(byte) {
                self.column = self.column.saturating_add(1);
            }
        }
        self
    }
}

/// Writes `line:column`, the form editors and compilers use after a file name.
impl fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.line, self.column)
    }
}

/// How many bytes apart the checkpoints of a [`Locator`] are: a lookup scans at most this many
/// bytes, and the checkpoints take 8 bytes for each this many bytes of text.
const CHECKPOINT_BYTES: usize = 256;

/// Turns byte offsets into locations in a bounded time each, in any order, so that a file with
/// many problems on one long line is still reported quickly.
#[derive(Debug)]
pub(crate) struct Locator<'text> {
    bytes: &'text [u8],
    /// The location of every multiple of [`CHECKPOINT_BYTES`] up to the length of the text.
    checkpoints: Vec<Location>,
}

impl<'text> Locator<'text> {
    /// Indexes `text`.
    pub(crate) fn new(text: &'text str) -> Self {
        let bytes = text.as_bytes();
        let mut checkpoints = Vec::with_capacity(bytes.len() / CHECKPOINT_BYTES + 1);
        let mut at = Location::START;
        checkpoints.push(at);
        for chunk in bytes.as_chunks::<CHECKPOINT_BYTES>().0 {
            at = at.advance(chunk);
            checkpoints.push(at);
        }
        Self { bytes, checkpoints }
    }

    /// Returns the location of the byte at `offset`, or of the end of the text past it.
    pub(crate) fn locate(&self, offset: usize) -> Location {
        let offset = offset.min(self.bytes.len());
        let block = offset / CHECKPOINT_BYTES;
        self.checkpoints[block].advance(&self.bytes[block * CHECKPOINT_BYTES..offset])
    }
}

/// Reports whether `byte` continues a UTF-8 sequence rather than starting a character.
fn is_continuation(byte: u8) -> bool {
    byte & 0b1100_0000 == 0b1000_0000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locates_lines_and_character_columns_across_checkpoints() {
        let long = "x".repeat(CHECKPOINT_BYTES * 2);
        let text = format!("a = 1\r\n\u{E9}\u{3042}b\n{long}c");
        let locator = Locator::new(&text);
        let at = |line, column| Location { line, column };
        for (offset, want) in [
            (0, at(1, 1)),
            (4, at(1, 5)),
            // The carriage return is a character of the line it ends.
            (5, at(1, 6)),
            (7, at(2, 1)),
            // Two characters, five bytes, come before `b`.
            (12, at(2, 3)),
            (14 + CHECKPOINT_BYTES * 2, at(3, 513)),
            (usize::MAX, at(3, 514)),
        ] {
            assert_eq!(locator.locate(offset), want, "offset {offset}");
        }
    }
}
