//! A line typed in raw mode: its text, edited key by key and checked when Enter is pressed, and
//! its drawing. A hidden line's text is never drawn, and every buffer it lies in is wiped when it
//! is dropped.

use pandra_console::prompt_state::{HIDDEN_MASK, LinePromptState};
use pandra_ops::TextCheck;
use pandra_package::{Escaped, Untrusted};

use super::keys::Key;
use super::list::wrap_to_width;
use crate::render::display_width;

/// What a line takes.
#[derive(Debug, Clone, Copy)]
pub(super) enum LineKind<'a> {
    /// Text shown as it is typed, `default` taken for an empty line, and checked by `check`.
    Text {
        default: Option<&'a str>,
        check: &'a TextCheck,
    },
    /// A hidden value, which may not be empty.
    Hidden,
}

/// What a key did to a [`Line`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LineState {
    /// The line is still being typed.
    Open,
    /// Enter took the text.
    Done,
    /// Escape was pressed, which goes back or cancels.
    Escape,
    /// The question was cancelled.
    Cancelled,
    /// Bytes that are not UTF-8 were typed.
    Invalid,
}

/// A line being typed, and the reason its last Enter was refused.
pub(super) struct Line {
    state: LinePromptState,
    error: Option<String>,
}

impl Line {
    /// A line that starts with `initial`.
    pub(super) fn new(initial: &str) -> Self {
        Self {
            state: LinePromptState::new(initial),
            error: None,
        }
    }

    /// The line with `error` shown under it, as the reason an earlier answer was refused.
    pub(super) fn refused(mut self, error: Option<&str>) -> Self {
        self.error = error.map(str::to_owned);
        self
    }

    /// Acts on `key`.
    pub(super) fn press(&mut self, key: Key, kind: &LineKind<'_>) -> LineState {
        match key {
            Key::Char(c) => self.state.push(c),
            Key::Backspace => {
                self.state.pop();
            }
            Key::ClearLine => self.state.clear(),
            Key::Enter => return self.enter(kind),
            Key::Escape => return LineState::Escape,
            Key::Cancel => return LineState::Cancelled,
            Key::Invalid => return LineState::Invalid,
            Key::Up | Key::Down | Key::Toggle | Key::Other => {}
        }
        LineState::Open
    }

    /// Takes the text, or the default for an empty line, when the check passes; keeps the line
    /// with the reason otherwise.
    fn enter(&mut self, kind: &LineKind<'_>) -> LineState {
        let checked = match *kind {
            LineKind::Text { default, check } => self.state.submit_text(default, check),
            LineKind::Hidden => self.state.submit_text(None, &TextCheck::NotEmpty),
        };
        match checked {
            Ok(()) => LineState::Done,
            Err(reason) => {
                self.error = Some(reason);
                LineState::Open
            }
        }
    }

    /// The text typed.
    pub(super) fn text(&self) -> &str {
        self.state.as_str()
    }

    /// Moves the text out, leaving the line empty.
    pub(super) fn take(&mut self) -> String {
        self.state.take()
    }
}

/// What the `✓` line of an answered question shows of `text`: a hidden value as a fixed mask,
/// whatever its length.
pub(super) fn shown_answer<'a>(kind: &LineKind<'_>, text: &'a str) -> &'a str {
    match kind {
        LineKind::Text { .. } => text,
        LineKind::Hidden => HIDDEN_MASK,
    }
}

/// The rows that draw a typed question.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Drawn {
    /// The rows, the typed line's first.
    pub(super) rows: Vec<String>,
    /// How many of the rows are the typed line's, before the reason.
    pub(super) input: usize,
}

/// The lines of a typed question: `? `, the question, the default in parentheses or `(hidden)`, a
/// colon, and the text typed, nothing of it for a hidden line, cut into rows of `width` columns;
/// then the reason of a refused answer, wrapped, in the rows left of `height`, so that the typed
/// line stays on a terminal of `height` rows. A reason cut short ends with a row of `...`.
pub(super) fn render(
    question: &str,
    line: &Line,
    kind: &LineKind<'_>,
    (width, height): (usize, usize),
) -> Drawn {
    let input = match *kind {
        LineKind::Text {
            default: Some(default),
            ..
        } => format!(
            "? {question} ({}): {}",
            Untrusted(default),
            live(line.text())
        ),
        LineKind::Text { default: None, .. } => format!("? {question}: {}", live(line.text())),
        LineKind::Hidden => format!("? {question} (hidden): "),
    };
    let mut rows = cut_to_width(&input, width);
    let input = rows.len();
    if let Some(error) = &line.error {
        let room = height.saturating_sub(input);
        let mut reason = reason_rows(error, width);
        if reason.len() > room {
            reason.truncate(room);
            if let Some(last) = reason.last_mut() {
                "...".clone_into(last);
            }
        }
        rows.extend(reason);
    }
    Drawn { rows, input }
}

/// The most characters of a typed line shown while it is typed: its end, where the user edits.
const LIVE_CHARS: usize = 200;

/// The end of `text` that a typed line shows, escaped: at most [`LIVE_CHARS`] characters, after
/// `...` when the start is left out.
fn live(text: &str) -> String {
    match text.char_indices().rev().nth(LIVE_CHARS - 1) {
        Some((start, _)) if start > 0 => format!("...{}", Escaped(&text[start..])),
        _ => Escaped(text).to_string(),
    }
}

/// The rows of a refusal's `reason`, each of its lines wrapped to `width`.
fn reason_rows(reason: &str, width: usize) -> Vec<String> {
    reason
        .lines()
        .flat_map(|line| wrap_to_width(line, width))
        .collect()
}

/// `text` cut into rows of at most `width` columns, as a terminal wraps what is typed.
fn cut_to_width(text: &str, width: usize) -> Vec<String> {
    let mut rows = vec![String::new()];
    let mut used = 0;
    for c in text.chars() {
        let columns = display_width(c.encode_utf8(&mut [0; 4]));
        if used + columns > width.max(1) && used > 0 {
            rows.push(String::new());
            used = 0;
        }
        rows.last_mut().expect("a row").push(c);
        used += columns;
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    use Key::{Backspace, Char, ClearLine, Enter};

    fn typed(line: &mut Line, kind: &LineKind<'_>, keys: &[Key]) -> LineState {
        let mut state = LineState::Open;
        for &key in keys {
            state = line.press(key, kind);
        }
        state
    }

    #[test]
    fn a_line_edits_and_checks_in_place() {
        let any = TextCheck::Any;
        let not_empty = TextCheck::NotEmpty;
        let text = LineKind::Text {
            default: None,
            check: &any,
        };
        let with_default = LineKind::Text {
            default: Some("d"),
            check: &any,
        };
        let needed = LineKind::Text {
            default: None,
            check: &not_empty,
        };
        let rows: [(&str, LineKind<'_>, &[Key], LineState, &str); 8] = [
            (
                "backspace",
                text,
                &[Char('a'), Char('é'), Backspace],
                LineState::Open,
                "a",
            ),
            (
                "clear",
                text,
                &[Char('a'), Char('b'), ClearLine],
                LineState::Open,
                "",
            ),
            (
                "tab",
                text,
                &[Char('a'), Char('\t'), Char('b'), Enter],
                LineState::Done,
                "a\tb",
            ),
            ("default", with_default, &[Enter], LineState::Done, "d"),
            (
                "hidden empty",
                LineKind::Hidden,
                &[Enter],
                LineState::Open,
                "",
            ),
            (
                "escape",
                text,
                &[Char('a'), Key::Escape],
                LineState::Escape,
                "a",
            ),
            ("cancel", text, &[Key::Cancel], LineState::Cancelled, ""),
            (
                "invalid",
                LineKind::Hidden,
                &[Key::Invalid],
                LineState::Invalid,
                "",
            ),
        ];
        for (row, kind, keys, state, expected) in rows {
            let mut line = Line::new("");
            assert_eq!(typed(&mut line, &kind, keys), state, "{row}");
            assert_eq!(line.take(), expected, "{row}");
        }

        let mut line = Line::new("");
        assert_eq!(line.press(Enter, &needed), LineState::Open);
        assert_eq!(line.error.as_deref(), Some("a value is needed"));
        assert_eq!(
            typed(&mut line, &needed, &[Char('x'), Enter]),
            LineState::Done
        );
        assert_eq!(line.take(), "x");
    }

    #[test]
    fn a_long_line_keeps_its_text_when_it_grows() {
        let mut line = Line::new("");
        for _ in 0..5000 {
            line.press(Char('a'), &LineKind::Hidden);
        }
        assert_eq!(line.press(Enter, &LineKind::Hidden), LineState::Done);
        assert_eq!(line.take(), "a".repeat(5000));
    }

    #[test]
    fn a_hidden_line_shows_nothing_typed() {
        let mut line = Line::new("");
        for c in "secret-1".chars() {
            line.press(Char(c), &LineKind::Hidden);
        }
        let rows = render("Value", &line, &LineKind::Hidden, (80, 24)).rows;
        assert_eq!(rows, ["? Value (hidden): "]);
        assert!(!rows.concat().contains('s'), "{rows:?}");
        for value in ["a", &"b".repeat(40)] {
            assert_eq!(shown_answer(&LineKind::Hidden, value), "********");
        }
    }

    #[test]
    fn a_text_line_shows_its_default_and_error() {
        let any = TextCheck::Any;
        let kind = LineKind::Text {
            default: Some("w-api-key"),
            check: &any,
        };
        let mut line = Line::new("x");
        assert_eq!(
            render("Secret name", &line, &kind, (80, 24)).rows,
            ["? Secret name (w-api-key): x"]
        );
        line.error = Some("the file already defines secret x".to_owned());
        assert_eq!(
            render("Secret name", &line, &kind, (80, 24)).rows,
            [
                "? Secret name (w-api-key): x",
                "the file already defines secret x"
            ]
        );
    }

    #[test]
    fn a_line_asked_again_shows_each_line_of_its_refusal_under_it() {
        let not_blank = TextCheck::NotBlank;
        let kind = LineKind::Text {
            default: None,
            check: &not_blank,
        };
        let line = Line::new("false").refused(Some("`false` failed\nTo sign in:\n  login"));
        assert_eq!(
            render("Command", &line, &kind, (80, 24)),
            Drawn {
                rows: lines(&[
                    "? Command: false",
                    "`false` failed",
                    "To sign in:",
                    "  login"
                ]),
                input: 1
            }
        );
    }

    #[test]
    fn a_refusal_taller_than_the_terminal_is_cut_below_the_line() {
        let not_blank = TextCheck::NotBlank;
        let kind = LineKind::Text {
            default: None,
            check: &not_blank,
        };
        let line = Line::new("false").refused(Some("one\ntwo\nthree\nfour"));
        // Rows: one terminal of four rows, then a line typed over two rows.
        let rows = [
            ((80, 4), lines(&["? Command: false", "one", "two", "..."])),
            ((12, 4), lines(&["? Command: f", "alse", "one", "..."])),
            ((80, 1), lines(&["? Command: false"])),
        ];
        for (size, expected) in rows {
            assert_eq!(
                render("Command", &line, &kind, size).rows,
                expected,
                "{size:?}"
            );
        }
    }

    fn lines(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|&line| line.to_owned()).collect()
    }

    #[test]
    fn a_long_line_shows_its_end() {
        let any = TextCheck::Any;
        let kind = LineKind::Text {
            default: None,
            check: &any,
        };
        let text = format!("{}{}", "a".repeat(250), "b".repeat(200));
        let line = Line::new(&text);
        let shown = render("Path", &line, &kind, (1000, 24)).rows.concat();
        assert_eq!(shown, format!("? Path: ...{}", "b".repeat(200)));
    }
}
