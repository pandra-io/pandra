//! The text of the instructions and the prompt: each part normalized, then the parts
//! joined.

/// The byte order mark that one part may start with.
const BYTE_ORDER_MARK: char = '\u{FEFF}';

/// What separates two joined parts: one blank line.
const PART_SEPARATOR: &str = "\n\n";

/// Why a part of the instructions or the prompt cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TextError {
    /// The part is not valid UTF-8.
    #[error("the text is not valid UTF-8")]
    NotUtf8,
    /// Nothing is left of the part once its trailing whitespace is trimmed.
    #[error("the text is empty once trailing whitespace is trimmed")]
    Empty,
}

/// Returns one part, a file or inline text, as it is joined: UTF-8, without one leading byte
/// order mark and without trailing whitespace, its line endings kept as written.
///
/// Whitespace is Unicode `White_Space`, which includes `\r`, so a part ending in `\r\n` loses it
/// while its inner `\r\n` stay.
///
/// # Errors
///
/// [`TextError::NotUtf8`] for bytes that are not UTF-8, and [`TextError::Empty`] when nothing is
/// left after trimming.
pub fn normalize_part(bytes: &[u8]) -> Result<String, TextError> {
    let text = std::str::from_utf8(bytes).map_err(|_| TextError::NotUtf8)?;
    let text = text.trim_prefix(BYTE_ORDER_MARK).trim_end();
    if text.is_empty() {
        return Err(TextError::Empty);
    }
    Ok(text.to_owned())
}

/// Joins normalized parts in order with one blank line between them, and ends the result with
/// one newline.
pub fn join_parts(parts: &[String]) -> String {
    let mut joined = parts.join(PART_SEPARATOR);
    joined.push('\n');
    joined
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_a_part() {
        let cases: [(&[u8], Result<&str, TextError>); 5] = [
            (b"\xEF\xBB\xBFhello  \n\n", Ok("hello")),
            (b"a\r\nb\r\n", Ok("a\r\nb")),
            // Only one byte order mark is removed; the second is text.
            (b"\xEF\xBB\xBF\xEF\xBB\xBFx", Ok("\u{FEFF}x")),
            (b"  \n", Err(TextError::Empty)),
            (b"\xFF", Err(TextError::NotUtf8)),
        ];
        for (bytes, want) in cases {
            assert_eq!(
                normalize_part(bytes),
                want.map(str::to_owned),
                "input {bytes:?}"
            );
        }
    }

    #[test]
    fn joins_parts_with_a_blank_line_and_a_final_newline() {
        let parts = ["a".to_owned(), "a\r\nb".to_owned()];
        assert_eq!(join_parts(&parts), "a\n\na\r\nb\n");
    }
}
