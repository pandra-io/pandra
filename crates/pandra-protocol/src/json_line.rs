//! A document as one line of JSON that a terminal shows as it is.

use std::fmt::Write as _;

use pandra_package::needs_escape;

/// `value` as one line of JSON, with its newline, and with each character JSON leaves as it is but
/// a terminal acts on or hides, such as DEL, a C1 control, or a bidirectional override, written as
/// a JSON escape, so the text a document carries cannot drive or reorder what a terminal shows.
///
/// # Panics
///
/// When `value` cannot be serialized, which no document of this crate can be.
#[must_use]
pub fn json_line<T: serde::Serialize>(value: &T) -> String {
    let json = serde_json::to_string(value).expect("documents contain only serializable data");
    let mut text = String::with_capacity(json.len() + 1);
    for c in json.chars() {
        // JSON escapes the other controls itself, and the quote and backslash are its syntax.
        if c >= ' ' && !matches!(c, '"' | '\\') && needs_escape(c) {
            let mut units = [0; 2];
            for unit in c.encode_utf16(&mut units) {
                let _ = write!(text, "\\u{unit:04x}");
            }
        } else {
            text.push(c);
        }
    }
    text.push('\n');
    text
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::json_line;

    #[test]
    fn json_lines_escape_what_a_terminal_acts_on() {
        let document = json!({ "text": "\u{1B}\u{7F}\u{85}\u{202E}\u{E0041}\"\\é" });

        let line = json_line(&document);

        assert_eq!(
            line,
            "{\"text\":\"\\u001b\\u007f\\u0085\\u202e\\udb40\\udc41\\\"\\\\é\"}\n"
        );
        let read: Value = serde_json::from_str(&line).expect("still JSON");
        assert_eq!(read, document);
    }
}
