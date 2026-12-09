//! A list chosen with the arrow keys: its state and its drawing, pure so that they can be tested
//! without a terminal.

use std::fmt::Write as _;

use pandra_console::prompt_state::ListPromptState;
use pandra_ops::{Choice, Question, Selection};
use pandra_package::{Escaped, Untrusted};

use super::keys::Key;
use crate::render::{COLUMN_GAP, display_width, fit_columns, shell_lines, truncate_to_width};

/// The rows of a list frame that are neither choices nor message lines: the column headings. The
/// choices get the rest of the terminal, so that a redraw never moves past the top of the screen.
pub(super) const HEADING_ROWS: usize = 1;

/// What marks the row the cursor is on, and the same width of nothing on every other row.
const CURSOR_MARK: &str = "> ";
const NO_CURSOR_MARK: &str = "  ";

/// Where a list stands: its selection state, the window of rows shown, and the narrowing query.
#[derive(Debug)]
pub(super) struct Picker {
    state: ListPromptState,
    /// The first position in `state.rows()` shown.
    top: usize,
    /// How many rows are shown at once.
    visible: usize,
    /// What was typed into a narrowed list.
    query: String,
}

/// What a key did to a [`Picker`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PickerState {
    /// The list is still shown.
    Open,
    /// The choice is made: the indices of the chosen rows, in order.
    Done(Vec<usize>),
    /// The question was cancelled.
    Cancelled,
    /// Escape was pressed, which goes back or cancels.
    Escape,
}

/// What Escape does at a question, which its hint says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EscapeKey {
    /// Goes back to the question before.
    GoesBack,
    /// Cancels the question.
    Cancels,
}

impl Picker {
    /// The list a question of `choices` taking `selection` asks, `visible` rows shown at a time,
    /// starting with `checked` toggled for [`Selection::Many`] or the cursor on the first valid
    /// index of `checked` otherwise: typing narrows a [`Selection::Narrowed`] list, keeping its
    /// last `kept` choices.
    pub(super) fn asking(
        choices: &[Choice],
        selection: Selection,
        checked: &[usize],
        kept: usize,
        visible: usize,
    ) -> Self {
        let mut picker = Self {
            state: ListPromptState::new(choices, selection, checked, kept),
            top: 0,
            visible: visible.max(1),
            query: String::new(),
        };
        picker.scroll_to_cursor();
        picker
    }

    /// What was typed into a narrowed list.
    fn query(&self) -> &str {
        &self.query
    }

    /// Lists the rows that hold every word of the query, with the cursor on the first.
    fn narrow(&mut self) {
        self.state.narrow(&self.query);
        self.top = 0;
    }

    /// Acts on `key`.
    pub(super) fn press(&mut self, key: Key) -> PickerState {
        let selection = self.state.selection();
        match key {
            Key::Up => {
                self.state.move_up(1);
                self.scroll_to_cursor();
            }
            Key::Down => {
                self.state.move_down(1);
                self.scroll_to_cursor();
            }
            Key::Toggle => self.state.toggle_current(),
            Key::Enter => {
                let current = self.state.selected_row();
                return PickerState::Done(match selection {
                    Selection::One => current.into_iter().collect(),
                    // Nothing listed is nothing to choose: the query is changed or cancelled.
                    Selection::Narrowed => match current {
                        Some(row) => vec![row],
                        None => return PickerState::Open,
                    },
                    Selection::Many => self.state.selected_many(),
                });
            }
            Key::Char(c) if selection == Selection::Narrowed => {
                self.query.push(c);
                self.narrow();
            }
            Key::Backspace if selection == Selection::Narrowed => {
                if self.query.pop().is_some() {
                    self.narrow();
                }
            }
            Key::Cancel => return PickerState::Cancelled,
            Key::Escape => return PickerState::Escape,
            Key::Char(_) | Key::Backspace | Key::ClearLine | Key::Invalid | Key::Other => {}
        }
        PickerState::Open
    }

    /// The choice the cursor is on, `None` when a narrowed list lists none.
    pub(super) fn cursor(&self) -> Option<usize> {
        self.state.selected_row()
    }

    /// The choices shown, by index: at most `visible` of them, always including the cursor's.
    fn window(&self) -> &[usize] {
        let rows = self.state.rows();
        &rows[self.top..(self.top + self.visible).min(rows.len())]
    }

    /// Moves the window as little as it takes to show the cursor's row.
    fn scroll_to_cursor(&mut self) {
        let cursor = self.state.cursor();
        if cursor < self.top {
            self.top = cursor;
        } else if cursor >= self.top + self.visible {
            self.top = cursor + 1 - self.visible;
        }
    }
}

/// The lines of a list: the question's last line after `? `, with how to answer it, the column headings
/// when there are any, and the rows in `picker`'s window, with `>` on the cursor's row and `[x]`
/// or `[ ]` on each row of a [`Selection::Many`]. Cells are made inert, the question's cuttable
/// columns are shortened as a table's are when the rows are wider than `width`, columns are padded
/// to their widest cell, and every line is cut to `width` columns.
pub(super) fn render(
    question: &Question,
    picker: &Picker,
    escape: EscapeKey,
    width: usize,
) -> Vec<String> {
    let Question::Select {
        message,
        header,
        choices,
        selection,
        cuttable,
        ..
    } = question
    else {
        return Vec::new();
    };
    let question_line = shell_lines(message).pop().unwrap_or_default();
    let mut lines = message_block(&question_line, *selection, escape, width);

    let escaped = |cells: &[String]| -> Vec<String> {
        cells
            .iter()
            .map(|cell| Untrusted(cell).to_string())
            .collect()
    };
    if *selection == Selection::Narrowed {
        // The query's end, as a line editor keeps the cursor in view.
        let room = width.saturating_sub(display_width("Narrow: "));
        let line = format!("Narrow: {}", query_tail(picker.query(), room));
        lines.push(truncate_to_width(&line, width).to_owned());
    }
    let (checked, unchecked, no_check) = match selection {
        Selection::One | Selection::Narrowed => ("", "", ""),
        Selection::Many => ("[x] ", "[ ] ", "    "),
    };
    // The headings first, as the cut never shortens a column below its heading. Columns fit the
    // rows shown, so that a long list's widest cell elsewhere does not push the others aside.
    let window = picker.window();
    let mut table: Vec<Vec<String>> = std::iter::once(escaped(header))
        .chain(window.iter().map(|&row| escaped(&choices[row].cells)))
        .collect();
    let widths = fit_columns(
        &mut table,
        width.saturating_sub(display_width(NO_CURSOR_MARK) + display_width(no_check)),
        cuttable,
    );
    let header = table.remove(0);
    let rows = table;
    let line = |mark: &str, check: &str, cells: &[String]| {
        let mut line = format!("{mark}{check}");
        for (column, width) in widths.iter().enumerate() {
            if column > 0 {
                line.push_str(COLUMN_GAP);
            }
            let cell = cells.get(column).map_or("", String::as_str);
            line.push_str(cell);
            let _ = write!(
                line,
                "{:pad$}",
                "",
                pad = width.saturating_sub(display_width(cell))
            );
        }
        line.trim_end().to_owned()
    };

    let mut list = Vec::new();
    if !header.is_empty() {
        list.push(line(NO_CURSOR_MARK, no_check, &header));
    }
    for (&row, cells) in window.iter().zip(&rows) {
        let mark = if Some(row) == picker.cursor() {
            CURSOR_MARK
        } else {
            NO_CURSOR_MARK
        };
        let check = if picker.state.is_checked(row) {
            checked
        } else {
            unchecked
        };
        list.push(line(mark, check, cells));
    }
    if window.is_empty() && *selection == Selection::Narrowed {
        list.push(format!("{NO_CURSOR_MARK}(no row matches what was typed)"));
    }
    // The question wraps, so that what the input is for is never cut; the list's rows are cut.
    lines.extend(
        list.iter()
            .map(|line| truncate_to_width(line, width).to_owned()),
    );
    lines
}

/// The end of `query` that fits in `columns` once escaped, each character's escape kept whole,
/// since a pasted control or format character would otherwise act on the terminal.
fn query_tail(query: &str, columns: usize) -> String {
    let mut used = 0;
    let mut start = query.len();
    for (index, c) in query.char_indices().rev() {
        let shown = display_width(&Escaped(c.encode_utf8(&mut [0; 4])).to_string());
        if used + shown > columns {
            break;
        }
        used += shown;
        start = index;
    }
    Escaped(&query[start..]).to_string()
}

/// The question's line, already escaped, after `? ` and with the keys' hint, wrapped to `width`
/// columns; the hint of a list of one choice names where Escape goes.
pub(super) fn message_block(
    question: &str,
    selection: Selection,
    escape: EscapeKey,
    width: usize,
) -> Vec<String> {
    let hint = match (selection, escape) {
        (Selection::One, EscapeKey::GoesBack) => {
            "arrows move, enter chooses, esc goes back, q cancels"
        }
        (Selection::One, EscapeKey::Cancels) => "arrows move, enter chooses, q cancels",
        (Selection::Narrowed, EscapeKey::GoesBack) => {
            "type to narrow, arrows move, enter chooses, esc goes back"
        }
        (Selection::Narrowed, EscapeKey::Cancels) => {
            "type to narrow, arrows move, enter chooses, esc cancels"
        }
        (Selection::Many, _) => "arrows move, space toggles, enter confirms, q cancels",
    };
    wrap_to_width(&format!("? {question} ({hint})"), width)
}

/// `line` in pieces of at most `width` columns, broken after a space when the piece has one; a
/// character wider than `width` is a piece of its own.
pub(super) fn wrap_to_width(mut line: &str, width: usize) -> Vec<String> {
    let mut pieces = Vec::new();
    loop {
        let mut head = truncate_to_width(line, width);
        if head.is_empty() {
            head = line.chars().next().map_or("", |c| &line[..c.len_utf8()]);
        }
        if head.len() < line.len()
            && !line[head.len()..].starts_with(' ')
            && let Some(space) = head.rfind(' ').filter(|&space| space > 0)
        {
            head = &head[..=space];
        }
        pieces.push(head.trim_end().to_owned());
        line = line[head.len()..].trim_start_matches(' ');
        if line.is_empty() {
            return pieces;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use Key::{Backspace, Cancel, Char, Down, Enter, Toggle, Up};

    fn picker(choices: usize, selection: Selection, checked: &[usize], visible: usize) -> Picker {
        let choices: Vec<Choice> = (0..choices).map(|_| Choice { cells: Vec::new() }).collect();
        Picker::asking(&choices, selection, checked, 0, visible)
    }

    #[test]
    fn typing_keeps_the_type_row() {
        let choices: Vec<Choice> = ["gpt-6", "gpt-6-mini", "+ fast", "+ Type a model name"]
            .iter()
            .map(|cell| Choice {
                cells: vec![(*cell).to_owned()],
            })
            .collect();
        let mut picker = Picker::asking(&choices, Selection::Narrowed, &[], 1, 10);
        for c in "mini".chars() {
            picker.press(Char(c));
        }
        picker.press(Down);
        assert_eq!(picker.press(Enter), PickerState::Done(vec![3]));
    }

    #[test]
    fn one_choice_follows_the_cursor() {
        let mut picker_a = picker(3, Selection::One, &[], 10);
        for _ in 0..3 {
            assert_eq!(picker_a.press(Down), PickerState::Open);
        }
        assert_eq!(picker_a.cursor(), Some(2));
        assert_eq!(picker_a.press(Enter), PickerState::Done(vec![2]));

        let mut picker_b = picker(3, Selection::One, &[], 10);
        picker_b.press(Up);
        assert_eq!(picker_b.cursor(), Some(0));
    }

    #[test]
    fn one_choice_starts_on_its_checked_row_in_view() {
        // Enter alone takes the row the list starts on, scrolled into the window, as when Escape
        // goes back to the list; a row past the list leaves the cursor on the first.
        let choices: Vec<Choice> = (0..10)
            .map(|row| Choice {
                cells: vec![format!("row {row}")],
            })
            .collect();
        for selection in [Selection::One, Selection::Narrowed] {
            let mut picker = Picker::asking(&choices, selection, &[5], 0, 3);
            assert_eq!(picker.window(), [3, 4, 5], "{selection:?}");
            assert_eq!(
                picker.press(Enter),
                PickerState::Done(vec![5]),
                "{selection:?}"
            );

            let mut picker = Picker::asking(&choices[..3], selection, &[7], 0, 10);
            assert_eq!(
                picker.press(Enter),
                PickerState::Done(vec![0]),
                "{selection:?}"
            );
        }
    }

    #[test]
    fn checked_rows_start_toggled() {
        // Enter alone takes the checked rows; a row past the list is ignored.
        let mut picker_a = picker(3, Selection::Many, &[0, 2, 7], 10);
        assert_eq!(picker_a.press(Enter), PickerState::Done(vec![0, 2]));

        let mut picker_b = picker(3, Selection::Many, &[0, 2], 10);
        picker_b.press(Toggle);
        assert_eq!(picker_b.press(Enter), PickerState::Done(vec![2]));
    }

    #[test]
    fn many_choices_are_the_toggled_rows() {
        let mut picker_a = picker(3, Selection::Many, &[], 10);
        picker_a.press(Toggle);
        picker_a.press(Down);
        picker_a.press(Toggle);
        assert_eq!(picker_a.press(Enter), PickerState::Done(vec![0, 1]));

        let mut picker_b = picker(3, Selection::Many, &[], 10);
        picker_b.press(Toggle);
        picker_b.press(Toggle);
        assert_eq!(picker_b.press(Enter), PickerState::Done(vec![]));

        let mut picker_c = picker(3, Selection::Many, &[], 10);
        picker_c.press(Toggle);
        assert_eq!(picker_c.press(Cancel), PickerState::Cancelled);
    }

    #[test]
    fn typing_narrows_to_rows_holding_every_word() {
        let choices: Vec<Choice> = [
            ["io.github.github/github-mcp-server", "Connect to GitHub"],
            ["com.acme/notes", "Notes for GitHub issues"],
            ["com.acme/slack", "Slack"],
        ]
        .iter()
        .map(|cells| Choice {
            cells: cells.iter().map(|&cell| cell.to_owned()).collect(),
        })
        .collect();
        let mut picker = Picker::asking(&choices, Selection::Narrowed, &[], 0, 10);
        for c in "GITHUB no".chars() {
            picker.press(Char(c));
        }
        assert_eq!(picker.window(), [1]);
        assert_eq!(picker.press(Enter), PickerState::Done(vec![1]));

        for _ in 0..3 {
            picker.press(Backspace);
        }
        assert_eq!(picker.query(), "GITHUB");
        assert_eq!(picker.window(), [0, 1]);
        picker.press(Down);
        assert_eq!(picker.cursor(), Some(1));

        // Nothing listed: Enter waits for another query, and Escape cancels.
        picker.press(Char('z'));
        assert_eq!(picker.cursor(), None);
        assert_eq!(picker.press(Enter), PickerState::Open);
        assert_eq!(picker.press(Cancel), PickerState::Cancelled);
    }

    #[test]
    fn window_scrolls_to_keep_the_cursor_shown() {
        let mut picker = picker(10, Selection::One, &[], 3);
        for _ in 0..5 {
            picker.press(Down);
        }
        assert_eq!(picker.window(), [3, 4, 5]);
        assert_eq!(picker.cursor(), Some(5));
        for _ in 0..3 {
            picker.press(Up);
        }
        assert_eq!(picker.window(), [2, 3, 4]);
        assert_eq!(picker.cursor(), Some(2));
    }

    fn question(selection: Selection) -> Question {
        let row = |cells: &[&str]| Choice {
            cells: cells.iter().map(|&cell| cell.to_owned()).collect(),
        };
        Question::Select {
            message: "Which session?".to_owned(),
            header: vec!["SESSION".to_owned(), "NAME".to_owned()],
            choices: vec![
                row(&["abc123", "a\u{1b}[31m"]),
                row(&["def456", "review of a very long name"]),
            ],
            selection,
            cuttable: vec![1],
            checked: Vec::new(),
            kept: 0,
        }
    }

    #[test]
    fn render_shows_the_query_and_an_empty_narrowed_list() {
        let question = question(Selection::Narrowed);
        let Question::Select { choices, .. } = &question else {
            unreachable!()
        };
        let mut picker = Picker::asking(choices, Selection::Narrowed, &[], 0, 10);
        for c in "review zzzz".chars() {
            picker.press(Char(c));
        }
        let lines = render(&question, &picker, EscapeKey::Cancels, 18);
        // Every line fits, so the frame is as tall as its lines: a query wider than the terminal
        // shows its end.
        for line in &lines {
            assert!(display_width(line) <= 18, "{line:?}");
        }
        assert_eq!(lines[1], "(type to narrow,");
        let narrow = lines.iter().position(|line| line.starts_with("Narrow: "));
        assert_eq!(
            narrow.map(|at| lines[at].as_str()),
            Some("Narrow: eview zzzz")
        );
        assert_eq!(lines[lines.len() - 2], "  SESSION  NAME");
        assert!(
            lines[lines.len() - 1].starts_with("  (no row matches"),
            "{lines:?}"
        );

        // A query of wide characters keeps the end that fits its columns, cut between
        // characters: six columns keep both wide characters and the two letters after them.
        let mut picker = Picker::asking(choices, Selection::Narrowed, &[], 0, 10);
        for c in "zz\u{6771}\u{4eac}zz".chars() {
            picker.press(Char(c));
        }
        let lines = render(&question, &picker, EscapeKey::Cancels, 14);
        assert!(
            lines.contains(&"Narrow: \u{6771}\u{4eac}zz".to_owned()),
            "{lines:?}"
        );

        // A pasted format or control character shows escaped, and the escaped form is what is
        // fitted, each escape whole: twelve columns keep `b`, `\u{9b}`, and `c`.
        let mut picker = Picker::asking(choices, Selection::Narrowed, &[], 0, 10);
        for c in "a\u{202e}b\u{9b}c".chars() {
            picker.press(Char(c));
        }
        let lines = render(&question, &picker, EscapeKey::Cancels, 40);
        assert!(
            lines.contains(&"Narrow: a\\u{202e}b\\u{9b}c".to_owned()),
            "{lines:?}"
        );
        let lines = render(&question, &picker, EscapeKey::Cancels, 20);
        assert!(lines.contains(&"Narrow: b\\u{9b}c".to_owned()), "{lines:?}");
    }

    #[test]
    fn render_escapes_cells_and_pads_columns() {
        let picker_a = picker(2, Selection::One, &[], 10);
        assert_eq!(
            render(&question(Selection::One), &picker_a, EscapeKey::Cancels, 80),
            [
                "? Which session? (arrows move, enter chooses, q cancels)",
                "  SESSION  NAME",
                "> abc123   a\\u{1b}[31m",
                "  def456   review of a very long name",
            ]
        );

        let mut picker_b = picker(2, Selection::Many, &[], 10);
        picker_b.press(Toggle);
        picker_b.press(Down);
        let lines = render(
            &question(Selection::Many),
            &picker_b,
            EscapeKey::Cancels,
            80,
        );
        assert_eq!(lines[1], "      SESSION  NAME");
        assert_eq!(lines[2], "  [x] abc123   a\\u{1b}[31m");
        assert_eq!(lines[3], "> [ ] def456   review of a very long name");
    }

    #[test]
    fn render_wraps_the_question_and_cuts_the_rows() {
        let picker = picker(2, Selection::One, &[], 10);
        let lines = render(&question(Selection::One), &picker, EscapeKey::Cancels, 20);
        // The question breaks at spaces, so no word is split across lines.
        let message = lines[..lines.len() - 3].join(" ");
        assert!(
            message.ends_with("(arrows move, enter chooses, q cancels)"),
            "the whole question shows: {lines:?}"
        );
        for line in &lines {
            assert!(display_width(line) <= 20, "{line:?}");
        }
        // The widest column gives up width, so its cell is cut with a mark.
        assert_eq!(lines[lines.len() - 1], "  def456   review...");
    }

    /// A row wider than the terminal gives up width in its cuttable columns, the widest first,
    /// each cut with `...`, until it fits, so the columns after them still show whole.
    #[test]
    fn render_cuts_the_widest_column_to_fit() {
        let cells = |cells: &[&str]| cells.iter().map(|&cell| cell.to_owned()).collect();
        let agent = format!("/home/me/{}", "projects/".repeat(6).trim_end_matches('/'));
        assert_eq!(agent.chars().count(), 62, "a long agent cell");
        let question = Question::Select {
            message: "Which session?".to_owned(),
            header: cells(&[
                "SESSION", "NAME", "AGENT", "HARNESS", "STATUS", "LAST RUN", "UPDATED",
            ]),
            choices: vec![Choice {
                cells: cells(&[
                    "9f2c4e1a7b3d",
                    "review-production-01",
                    &agent,
                    "claude-code",
                    "idle",
                    "completed",
                    "2 hours ago",
                ]),
            }],
            selection: Selection::One,
            cuttable: vec![1, 2],
            checked: Vec::new(),
            kept: 0,
        };
        let picker = picker(1, Selection::One, &[], 10);

        let lines = render(&question, &picker, EscapeKey::Cancels, 80);

        for line in &lines {
            assert!(display_width(line) <= 80, "{line:?}");
        }
        let row = lines.last().expect("the row");
        // Once AGENT is as narrow as NAME, both give up width: the row still ends whole.
        assert!(
            row.ends_with("...  claude-code  idle    completed  2 hours ago"),
            "{row:?}"
        );
        assert!(row.starts_with("> 9f2c4e1a7b3d  review"), "{row:?}");
    }

    #[test]
    fn render_shows_the_last_line_of_the_message_escaped() {
        let question = |message: &str| Question::Select {
            message: message.to_owned(),
            header: Vec::new(),
            choices: ["Use a saved secret", "Give its source"]
                .iter()
                .map(|&choice| Choice {
                    cells: vec![choice.to_owned()],
                })
                .collect(),
            selection: Selection::One,
            cuttable: vec![0],
            checked: Vec::new(),
            kept: 0,
        };
        let picker = picker(2, Selection::One, &[], 10);
        assert_eq!(
            render(
                &question(
                    "MCP server \"slack\"\n  Input: token\ntoken: How do you want to provide it?"
                ),
                &picker,
                EscapeKey::GoesBack,
                100
            ),
            [
                "? token: How do you want to provide it? (arrows move, enter chooses, esc goes back, q cancels)",
                "> Use a saved secret",
                "  Give its source",
            ]
        );

        let lines = render(
            &question("first\nUse \"a\\b\" \u{1b}[2J"),
            &picker,
            EscapeKey::Cancels,
            80,
        );
        assert_eq!(
            lines[0],
            "? Use \"a\\b\" \\u{1b}[2J (arrows move, enter chooses, q cancels)"
        );
    }

    #[test]
    fn the_list_hint_names_escape_only_where_it_goes_back() {
        for (selection, escape, hint) in [
            (
                Selection::One,
                EscapeKey::GoesBack,
                "(arrows move, enter chooses, esc goes back, q cancels)",
            ),
            (
                Selection::One,
                EscapeKey::Cancels,
                "(arrows move, enter chooses, q cancels)",
            ),
            (
                Selection::Narrowed,
                EscapeKey::GoesBack,
                "(type to narrow, arrows move, enter chooses, esc goes back)",
            ),
            (
                Selection::Narrowed,
                EscapeKey::Cancels,
                "(type to narrow, arrows move, enter chooses, esc cancels)",
            ),
        ] {
            let lines = message_block("Pick?", selection, escape, 80);
            assert!(
                lines.join(" ").ends_with(hint),
                "{selection:?}, {escape:?}: {lines:?}"
            );
        }
    }

    #[test]
    fn render_shows_only_the_window() {
        let mut picker = picker(2, Selection::One, &[], 1);
        picker.press(Down);
        let lines = render(&question(Selection::One), &picker, EscapeKey::Cancels, 80);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[2], "> def456   review of a very long name");
    }
}
