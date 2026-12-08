//! The terminal's cursor in a question's field: on the cell where typing goes, in sight, and
//! hidden where no text is typed.

use pandra_ops::{ConfirmDefault, Question, Selection, TextCheck};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::{Position, Rect};

use super::{asking, lines, list, list_of, text_field, typed};
use crate::style::{Coloring, Styles};
use crate::testing::{at_cursor, key};
use crate::widgets::question::{Asked, Escape, QuestionBox};

/// `questions` drawn as `drawn` draws them, and where the terminal shows its cursor; `None` when
/// the frame hides it.
fn drawn_cursor(
    questions: &QuestionBox,
    (width, height): (u16, u16),
    area: Rect,
) -> (Buffer, Option<Position>) {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("a test terminal");
    let styles = Styles::new(Coloring::On);
    terminal
        .draw(|frame| questions.draw(frame, area, &styles))
        .expect("draw");
    let backend = terminal.backend();
    let cursor = backend.cursor_visible().then(|| backend.cursor_position());
    (backend.buffer().clone(), cursor)
}

/// The cell under the cursor of `questions` drawn on a terminal of `size`, and the text left of
/// it; `None` when the frame hides the cursor.
fn under_cursor(questions: &QuestionBox, size: (u16, u16)) -> Option<(String, String)> {
    let (buffer, cursor) = drawn_cursor(questions, size, Rect::new(0, 0, size.0, size.1));
    cursor.map(|cursor| at_cursor(&buffer, cursor))
}

#[test]
fn the_cursor_stands_where_typing_goes() {
    let rows = [
        (
            "a text field",
            text_field("Reference", TextCheck::Any),
            "ghcr.io/acme/x",
            "› ghcr.io/acme/",
            "x",
        ),
        (
            "a hidden field",
            Asked::Secret("Paste it".to_owned()),
            "abc",
            "› **",
            "*",
        ),
        (
            "a narrowed list's words",
            list_of(Selection::Narrowed, &["alpha", "beta"]),
            "bet",
            "/ be",
            "t",
        ),
    ];
    for (row, asked, text, left, under) in rows {
        let mut questions = asking(asked, Escape::Cancels);
        typed(&mut questions, text);
        questions.handle(key(KeyCode::Left));
        let (shown_under, shown_left) =
            under_cursor(&questions, (120, 24)).unwrap_or_else(|| panic!("{row}: no cursor"));
        assert!(shown_left.ends_with(left), "{row}: {shown_left:?}");
        assert_eq!(shown_under, under, "{row}");
    }
}

#[test]
fn no_cursor_shows_without_a_field() {
    let rows = [
        ("a list", list("Which?", &["alpha", "beta"])),
        (
            "a yes or no question",
            Asked::Question(Question::Confirm {
                message: "Keep it?".to_owned(),
                default: ConfirmDefault::Yes,
            }),
        ),
    ];
    for (row, asked) in rows {
        let questions = asking(asked, Escape::Cancels);
        assert_eq!(under_cursor(&questions, (120, 24)), None, "{row}");
    }
}

#[test]
fn a_long_field_keeps_the_cursors_row_in_sight() {
    let mut field = asking(text_field("Name", TextCheck::Any), Escape::Cancels);
    field.paste(&format!("{}END", "x".repeat(237)));
    let (buffer, cursor) = drawn_cursor(&field, (40, 4), Rect::new(0, 0, 40, 4));
    let shown = lines(&buffer).join("\n");
    assert!(!shown.contains("bytes in all"), "{shown}");
    let (_, left) = at_cursor(&buffer, cursor.expect("a cursor at the end"));
    assert!(left.ends_with("END"), "{left:?}");
    field.handle(key(KeyCode::Home));
    let (under, left) = under_cursor(&field, (40, 4)).expect("a cursor at the start");
    assert_eq!(under, "x");
    assert!(left.ends_with("› "), "{left:?}");
}

#[test]
fn the_cursor_hides_while_the_narrowed_words_are_out_of_sight() {
    let names: Vec<String> = (0..30).map(|row| format!("row {row:02}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut questions = asking(list_of(Selection::Narrowed, &names), Escape::Cancels);
    for _ in 0..20 {
        questions.handle(key(KeyCode::Down));
    }
    let (buffer, cursor) = drawn_cursor(&questions, (40, 8), Rect::new(0, 0, 40, 8));
    let shown = lines(&buffer);
    assert!(!shown.iter().any(|line| line.contains("│ /")), "{shown:#?}");
    assert_eq!(cursor, None);
}
