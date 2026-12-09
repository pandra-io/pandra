use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use crate::testing::key;
use crate::widgets::typed::{FieldRow, Shown, Typed};

/// The mark of a field's first row.
const FIELD: &str = "› ";

/// The text of `lines`, each without its trailing spaces.
fn texts(lines: &[Line<'_>]) -> Vec<String> {
    lines
        .iter()
        .map(|line| line.to_string().trim_end().to_owned())
        .collect()
}

/// `c` with Control held.
fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

/// The character `c` typed.
fn ch(c: char) -> KeyEvent {
    key(KeyCode::Char(c))
}

#[test]
fn edits_at_the_cursor() {
    let left = key(KeyCode::Left);
    let right = key(KeyCode::Right);
    let home = key(KeyCode::Home);
    let end = key(KeyCode::End);
    let backspace = key(KeyCode::Backspace);
    let delete = key(KeyCode::Delete);
    // Each row: the text it starts with, the keys, then the text and the part before the cursor.
    let rows: [(&str, &str, Vec<KeyEvent>, &str, &str); 15] = [
        (
            "insert in the middle",
            "ac",
            vec![left, ch('b')],
            "abc",
            "ab",
        ),
        ("left over a wide character", "a界", vec![left], "a界", "a"),
        // A step per `char` would stop inside the grapheme.
        (
            "left over an accent",
            "e\u{301}x",
            vec![left, left],
            "e\u{301}x",
            "",
        ),
        ("right at the end", "ab", vec![right], "ab", "ab"),
        ("home", "abc", vec![home, ch('x')], "xabc", "x"),
        ("end", "abc", vec![home, end, ch('y')], "abcy", "abcy"),
        (
            "ctrl-a and ctrl-e",
            "abc",
            vec![ctrl('a'), ch('x'), ctrl('e'), ch('y')],
            "xabcy",
            "xabcy",
        ),
        (
            "backspace deletes a grapheme",
            "ae\u{301}",
            vec![backspace],
            "a",
            "a",
        ),
        (
            "backspace at the start",
            "ab",
            vec![home, backspace],
            "ab",
            "",
        ),
        (
            "delete after the cursor",
            "a界b",
            vec![home, right, delete],
            "ab",
            "a",
        ),
        ("delete at the end", "ab", vec![delete], "ab", "ab"),
        (
            "ctrl-u from the middle",
            "abc",
            vec![left, ctrl('u')],
            "",
            "",
        ),
        (
            "a control key types nothing",
            "ab",
            vec![ctrl('b')],
            "ab",
            "ab",
        ),
        // Two regional indicators are one flag: a cursor left between them would make Backspace
        // delete half of it.
        (
            "a deletion that joins a grapheme",
            "\u{1f1fa}-\u{1f1f8}x",
            vec![home, right, delete, backspace],
            "x",
            "",
        ),
        (
            "an insertion that joins a grapheme",
            "\u{1f1f8}x",
            vec![home, ch('\u{1f1fa}'), backspace],
            "x",
            "",
        ),
    ];
    for (row, initial, keys, text, before) in rows {
        let mut typed = Typed::new(initial);
        for key in keys {
            typed.edit(key);
        }
        assert_eq!((typed.text(), typed.before()), (text, before), "{row}");
    }
}

#[test]
fn pastes_at_the_cursor_without_control_characters() {
    // Each row: the text, the keys before the paste, what is pasted, the keys after it, then the
    // text and the part before the cursor.
    let rows = [
        (
            "in the middle",
            "ad",
            vec![key(KeyCode::Left)],
            "b\nc\u{7}",
            Vec::new(),
            "abcd",
            "abc",
        ),
        // The pasted indicator and the one after the cursor are one flag, which Backspace deletes
        // whole.
        (
            "joining a grapheme",
            "\u{1f1f8}x",
            vec![key(KeyCode::Home)],
            "\u{1f1fa}",
            vec![key(KeyCode::Backspace)],
            "x",
            "",
        ),
    ];
    for (row, initial, keys, pasted, after, text, before) in rows {
        let mut typed = Typed::new(initial);
        for key in keys {
            typed.edit(key);
        }
        typed.paste(pasted);
        for key in after {
            typed.edit(key);
        }
        assert_eq!((typed.text(), typed.before()), (text, before), "{row}");
    }
}

#[test]
fn its_debug_shows_no_text() {
    let shown = format!("{:?}", Typed::new("hunter2"));
    assert!(!shown.contains("hunter2"), "{shown}");
}

#[test]
fn field_rows_put_the_cursor_on_its_cell() {
    // Each row: the text shown, the cursor's byte, the width, then the rows and the cursor.
    let rows = [
        ("short", "abc", 1, 10, vec!["› abc"], (0, 3)),
        // A wrap between words would give `› ab`.
        (
            "between characters",
            "ab cd ef",
            4,
            6,
            vec!["› ab c", "  d ef"],
            (1, 2),
        ),
        (
            "a wide character starts the next row",
            "abc界",
            3,
            6,
            vec!["› abc", "  界"],
            (1, 2),
        ),
        ("a full last row", "abcd", 4, 6, vec!["› abcd", ""], (1, 2)),
        (
            "the end of a row with room",
            "abc",
            3,
            6,
            vec!["› abc"],
            (0, 5),
        ),
    ];
    for (row, shown, at, width, want, cursor) in rows {
        let field = FieldRow {
            mark: Span::raw(FIELD),
            shown: shown.to_owned(),
            style: Style::new(),
            at,
            placeholder: None,
        };
        let (lines, at) = field.rows(width);
        assert_eq!(
            (texts(&lines), at),
            (want.iter().map(|line| (*line).to_owned()).collect(), cursor),
            "{row}"
        );
    }
}

#[test]
fn a_hidden_texts_cursor_stands_on_its_star() {
    let mut typed = Typed::new("e\u{301}界x");
    typed.edit(key(KeyCode::Left));
    let field = typed.row(Span::raw(FIELD), Shown::Masked, Style::new());
    assert_eq!(field.shown, "***");
    assert_eq!(field.rows(20).1, (0, 4));
}

#[test]
fn an_escaped_texts_cursor_follows_its_escape() {
    let mut typed = Typed::new("a\u{202e}b");
    typed.edit(key(KeyCode::Left));
    let field = typed.row(Span::raw(FIELD), Shown::Escaped, Style::new());
    assert_eq!(field.shown, "a\\u{202e}b");
    assert_eq!(field.rows(20).1, (0, 11));
}
