//! What the questions of a command leave on the terminal: the lines that say what a question is
//! about, printed once for the questions that share them, and the `✓` line of each answer. Inside
//! a sequence it keeps what each answered question wrote, so that going back erases it. The text
//! it returns is written by the prompter in raw mode, so every line ends with a carriage return
//! and a line feed.

use std::sync::Arc;

use pandra_package::Untrusted;

use super::CRLF;
use super::list::wrap_to_width;
use crate::output::Above;
use crate::progress::{DONE_MARK, GREEN};
use crate::render::{Coloring, display_width, paint, terminal_rows};

/// Lines drawn above a question, wrapped as they were drawn.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Shown {
    /// The lines as the question gave them, which tell one context from another.
    text: Arc<str>,
    /// The lines as drawn, each ending with [`CRLF`].
    drawn: Arc<str>,
    /// The terminal rows they take.
    rows: usize,
}

/// What an answered question of a sequence wrote, and what was in effect around it.
#[derive(Debug)]
struct Entry {
    /// The rows of its own lead-in and of its `✓` line.
    rows: usize,
    /// The context in effect for the question.
    context: Option<Shown>,
    /// The context in effect before its lead-in.
    before: Option<Shown>,
    /// Whether anything was written before its lead-in.
    written_before: bool,
    /// Whether lines were written below it after it was answered, so that erasing up to it would
    /// erase them too.
    lost: bool,
}

/// What Escape does at a question.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Escape {
    /// Goes back: write the text, which erases the question and the earlier one's `✓` line.
    Back(String),
    /// Cancels: there is no earlier question to go back to.
    Cancel,
}

/// The questions' lines on the terminal.
#[derive(Debug, Default)]
pub(super) struct Screen {
    /// Whether the line above the cursor has text: a question's, or one another writer left.
    written: bool,
    /// The context in effect.
    context: Option<Shown>,
    /// The rows the current question's lead-in wrote: its context, and the blank line before it.
    lead_rows: usize,
    /// The context in effect before the current question's lead-in.
    before_lead: Option<Shown>,
    /// Whether anything was written before the current question's lead-in.
    written_before_lead: bool,
    /// The answered questions of the sequence, `None` outside one.
    sequence: Option<Vec<Entry>>,
}

impl Screen {
    /// Starts a sequence: Escape goes back from its second question on.
    pub(super) fn begin(&mut self) {
        self.sequence = Some(Vec::new());
    }

    /// Ends the sequence.
    pub(super) fn end(&mut self) {
        self.sequence = None;
    }

    /// Takes back the last answer of the sequence, which the next question asks again, on a
    /// terminal of `screen_rows` rows, the cursor below that answer's `✓` line. Returns the text
    /// that erases the answer's lead-in and `✓` line and restores the context in effect before
    /// them. When that is more than the screen holds, or lines were written below the answer since,
    /// it erases nothing, and going back from the next question erases only that question.
    pub(super) fn take_back(&mut self, screen_rows: usize) -> String {
        let Some(answered) = &mut self.sequence else {
            return String::new();
        };
        let Some(entry) = answered.pop() else {
            return String::new();
        };
        if entry.lost || entry.rows + 1 > screen_rows {
            for earlier in answered {
                earlier.lost = true;
            }
            return String::new();
        }
        self.context = entry.before;
        self.written = entry.written_before;
        erase(entry.rows + 1)
    }

    /// Sets what the line above the cursor is, as the command left it, so that the next context
    /// comes after a blank line only after a line with text.
    pub(super) fn set_above(&mut self, above: Above) {
        self.written = above == Above::Line;
    }

    /// What the line above the cursor is, as far as the questions know: a line with text, or
    /// nothing that needs a blank line after it.
    pub(super) fn above(&self) -> Above {
        if self.written {
            Above::Line
        } else {
            Above::Nothing
        }
    }

    /// Whether Escape at the current question goes back, rather than cancelling.
    pub(super) fn goes_back(&self) -> bool {
        self.sequence
            .as_ref()
            .is_some_and(|answered| !answered.is_empty())
    }

    /// What a question writes before its frame for `context`, its escaped lines before the last:
    /// nothing for no context, which keeps the one in effect, or for the context in effect;
    /// otherwise the context wrapped to `width`, after a blank line when a question wrote anything
    /// before.
    pub(super) fn lead_in(&mut self, context: &[String], width: usize) -> String {
        self.before_lead = self.context.clone();
        self.written_before_lead = self.written;
        self.lead_rows = 0;
        let text = context.join("\n");
        if context.is_empty()
            || self
                .context
                .as_ref()
                .is_some_and(|shown| *shown.text == *text)
        {
            return String::new();
        }
        let mut drawn = String::new();
        let mut rows = 0;
        for row in context
            .iter()
            .flat_map(|line| wrap_under_value(line, width))
        {
            // A word wider than the room is left for the terminal to wrap.
            rows += terminal_rows(&row, width);
            drawn.push_str(&row);
            drawn.push_str(CRLF);
        }
        let shown = Shown {
            text: text.into(),
            drawn: drawn.into(),
            rows,
        };
        let blank = if self.written { CRLF } else { "" };
        self.lead_rows += shown.rows + usize::from(self.written);
        let out = format!("{blank}{}", shown.drawn);
        self.context = Some(shown);
        self.written = true;
        out
    }

    /// The `✓` line of the question just answered, `summary`, wrapped to `width`; inside a
    /// sequence it is kept with the question's lead-in, so that going back erases both.
    pub(super) fn answered(&mut self, summary: &str, width: usize) -> String {
        let lines = wrap_to_width(summary, width);
        if let Some(answered) = &mut self.sequence {
            answered.push(Entry {
                rows: self.lead_rows + lines.len(),
                context: self.context.clone(),
                before: self.before_lead.clone(),
                written_before: self.written_before_lead,
                lost: false,
            });
        }
        self.lead_rows = 0;
        self.written = true;
        let mut out = lines.join(CRLF);
        out.push_str(CRLF);
        out
    }

    /// What Escape does at the current question, whose frame takes `frame_rows` rows of a
    /// terminal of `screen_rows` rows, the cursor on its last. Going back erases the frame, the
    /// question's own lead-in, and the earlier question's lead-in and `✓` line, and restores the
    /// context in effect before that lead-in. When that is more than the screen holds, or lines
    /// were written below the earlier question since, it erases only the frame and writes the
    /// earlier question's context again below.
    pub(super) fn escape(&mut self, screen_rows: usize, frame_rows: usize) -> Escape {
        let Some(entry) = self.sequence.as_mut().and_then(Vec::pop) else {
            return Escape::Cancel;
        };
        let rows = frame_rows + self.lead_rows + entry.rows;
        self.lead_rows = 0;
        if entry.lost || rows + 1 > screen_rows {
            if let Some(answered) = &mut self.sequence {
                for earlier in answered {
                    earlier.lost = true;
                }
            }
            let mut out = erase(frame_rows);
            if let Some(context) = &entry.context {
                out.push_str(CRLF);
                out.push_str(&context.drawn);
            }
            self.context = entry.context;
            return Escape::Back(out);
        }
        self.context = entry.before;
        self.written = entry.written_before;
        Escape::Back(erase(rows))
    }
}

/// Moves the cursor from the last of `rows` rows to the start of the first and clears from there
/// to the end of the screen.
pub(super) fn erase(rows: usize) -> String {
    match rows {
        0 => String::new(),
        1 => "\r\u{1b}[J".to_owned(),
        _ => format!("\r\u{1b}[{}A\u{1b}[J", rows - 1),
    }
}

/// The `✓` line of an answered question: the mark, green when `coloring` is on, the question,
/// already escaped, and the answer, escaped here.
pub(super) fn summary(question: &str, answer: &str, coloring: Coloring) -> String {
    format!(
        "{} {question} {}",
        paint(DONE_MARK, GREEN, coloring),
        Untrusted(answer)
    )
}

/// `line` in rows of at most `width` columns, as the console lays out a field: the rows after the
/// first start under the value, after a label such as `Digest:` and the spaces that align it, or
/// under the line's own text when it has no label, and break between words, each row the value's
/// text as it is. A word wider than the room stays whole on its row, wider than `width`, so that it
/// can still be copied, such as a digest.
fn wrap_under_value(line: &str, width: usize) -> Vec<String> {
    if display_width(line) <= width {
        return vec![line.to_owned()];
    }
    let (head, value) = line.split_at(value_start(line));
    let indent = line.len() - line.trim_start_matches(' ').len();
    // A column past half the terminal would leave each row a word or two, and the rows would
    // repeat its spaces far more often than the line has text.
    let column = [display_width(head), indent]
        .into_iter()
        .find(|&column| column <= width / 2)
        .unwrap_or(0);
    let mut rows = Vec::new();
    let mut prefix = head.to_owned();
    let mut room = width.saturating_sub(display_width(head));
    // The row being filled, as a range of `value`, and the columns it takes.
    let mut start = None;
    let mut end = 0;
    let mut used = 0;
    let mut at = 0;
    for word in value.split(' ') {
        let word_at = at;
        at += word.len() + 1;
        if word.is_empty() {
            continue;
        }
        let word_width = display_width(word);
        match start {
            // The spaces between two words take a column each.
            Some(row_start) if used + (word_at - end) + word_width > room => {
                rows.push(format!("{prefix}{}", &value[row_start..end]));
                prefix = " ".repeat(column);
                room = width - column;
                start = Some(word_at);
                used = word_width;
            }
            Some(_) => used += (word_at - end) + word_width,
            None => {
                start = Some(word_at);
                used = word_width;
            }
        }
        end = word_at + word.len();
    }
    rows.push(format!(
        "{prefix}{}",
        start.map_or("", |row_start| &value[row_start..end])
    ));
    rows
}

/// Where the value of `line` starts: after its indent, its label up to the first `:` that two or
/// more spaces follow, as they align a field's values, and those spaces, or after its indent
/// alone when it has no label.
fn value_start(line: &str) -> usize {
    let text = line.trim_start_matches(' ');
    let indent = line.len() - text.len();
    let Some(colon) = text.find(":  ") else {
        return indent;
    };
    let value = text[colon + 1..].trim_start_matches(' ');
    line.len() - value.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|&line| line.to_owned()).collect()
    }

    #[test]
    fn a_context_is_printed_once_and_a_new_one_after_a_blank_line() {
        let mut screen = Screen::default();
        assert_eq!(
            screen.lead_in(&lines(&["Server a", "  Input: x"]), 80),
            "Server a\r\n  Input: x\r\n"
        );
        screen.answered("✓ x? 1", 80);
        assert_eq!(screen.lead_in(&lines(&["Server a", "  Input: x"]), 80), "");
        screen.answered("✓ y? 2", 80);
        assert_eq!(screen.lead_in(&[], 80), "");
        screen.answered("✓ z? 3", 80);
        assert_eq!(
            screen.lead_in(&lines(&["Server b"]), 80),
            "\r\nServer b\r\n"
        );
        // A summary that ended with its own blank line: the next context needs none.
        screen.answered("\u{2713} w? 4", 80);
        screen.set_above(Above::Blank);
        assert_eq!(screen.lead_in(&lines(&["Server c"]), 80), "Server c\r\n");
    }

    #[test]
    fn a_wide_context_line_goes_on_under_its_value() {
        let digest = "sha256:0123456789abcdef0123";
        let rows = [
            (
                "a field's value wraps between words under the value",
                "  Description:  one two three four five six".to_owned(),
                32,
                "  Description:  one two three\r\n                four five six\r\n".to_owned(),
            ),
            (
                "a word wider than the room stays whole on the label's row",
                format!("  Digest:  {digest}"),
                24,
                format!("  Digest:  {digest}\r\n"),
            ),
            (
                "a word wider than the room starts a row under the value",
                format!("  Digest:  a {digest}"),
                24,
                format!("  Digest:  a\r\n           {digest}\r\n"),
            ),
            (
                "the spaces inside a value stay as they are",
                "  Runs:  echo 'a  b' c d e f".to_owned(),
                21,
                "  Runs:  echo 'a  b'\r\n         c d e f\r\n".to_owned(),
            ),
            (
                "a line without a label wraps under its own text",
                "    continued words here and more".to_owned(),
                20,
                "    continued words\r\n    here and more\r\n".to_owned(),
            ),
            (
                "a colon with one space after it is no label",
                "  Note: one two three four five".to_owned(),
                20,
                "  Note: one two\r\n  three four five\r\n".to_owned(),
            ),
            (
                "a value past half the terminal goes on under the indent",
                "  a hook command:  then many more words here and there".to_owned(),
                30,
                "  a hook command:  then many\r\n  more words here and there\r\n".to_owned(),
            ),
        ];
        for (row, line, width, expected) in rows {
            let mut screen = Screen::default();
            assert_eq!(screen.lead_in(&[line], width), expected, "{row}");
        }
    }

    #[test]
    fn going_back_erases_the_rows_of_wide_characters_a_terminal_moves_down() {
        let mut screen = Screen::default();
        screen.begin();
        // Five characters two columns wide on a terminal five columns wide: two fit each row, so
        // they take three rows, not the two their ten columns fill.
        screen.lead_in(&lines(&["\u{6f22}\u{5b57}\u{4e2d}\u{6587}\u{5b57}"]), 5);
        screen.answered("done", 5);
        screen.lead_in(&[], 5);
        // The frame (2), the answered question's line (1), and its context (3), the cursor on the
        // frame's last row.
        assert_eq!(
            screen.escape(24, 2),
            Escape::Back("\r\u{1b}[5A\u{1b}[J".to_owned())
        );
    }

    #[test]
    fn going_back_erases_the_wrapped_rows() {
        let mut screen = Screen::default();
        screen.begin();
        let first = lines(&["a".repeat(30).as_str()]);
        screen.lead_in(&first, 10);
        screen.answered("done", 10);
        screen.lead_in(&lines(&["b".repeat(20).as_str()]), 10);
        // The frame (2), the blank line and the new context (1 + 2), and the answered question's
        // context (3) and its line (1), the cursor on the frame's last row.
        assert_eq!(
            screen.escape(24, 2),
            Escape::Back("\r\u{1b}[8A\u{1b}[J".to_owned())
        );
        assert_eq!(
            screen.lead_in(&first, 10),
            format!("{}\r\n", "a".repeat(30))
        );

        // An answered question that continued under a one-row context, and a frame that takes
        // the rest of a screen of 5 rows: only the frame goes, and the context is written again
        // below it. The next Escape, which would fit, does the same, since the lines written
        // since lie between the earlier question and the cursor.
        let mut screen = Screen::default();
        screen.begin();
        let short = lines(&["a".repeat(10).as_str()]);
        screen.lead_in(&short, 10);
        screen.answered("one", 10);
        screen.lead_in(&[], 10);
        screen.answered("two", 10);
        screen.lead_in(&[], 10);
        assert_eq!(
            screen.escape(5, 4),
            Escape::Back("\r\u{1b}[3A\u{1b}[J\r\naaaaaaaaaa\r\n".to_owned())
        );
        assert_eq!(screen.lead_in(&[], 10), "");
        assert_eq!(
            screen.escape(5, 2),
            Escape::Back("\r\u{1b}[1A\u{1b}[J\r\naaaaaaaaaa\r\n".to_owned())
        );
    }

    #[test]
    fn going_back_from_a_question_asked_again_erases_the_answer_taken_back() {
        let mut screen = Screen::default();
        screen.begin();
        screen.lead_in(&[], 80);
        screen.answered("kind", 80);
        screen.lead_in(&[], 80);
        screen.answered("refused", 80);
        // The answer's line, from the row below it.
        assert_eq!(screen.take_back(24), "\r\u{1b}[1A\u{1b}[J");
        screen.lead_in(&[], 80);
        // The frame (2) and the earlier answer's line (1).
        assert_eq!(
            screen.escape(24, 2),
            Escape::Back("\r\u{1b}[2A\u{1b}[J".to_owned())
        );
        assert!(!screen.goes_back(), "no answer is left to go back to");
    }

    #[test]
    fn an_answer_taken_back_is_erased_only_within_the_screen() {
        // Rows: the screen's rows, what taking back the answer of one row writes, and what going
        // back from the next question writes.
        let rows = [
            // The answer and the cursor's row fit exactly: the earlier answer goes with the frame.
            ("fits", 2, "\r\u{1b}[1A\u{1b}[J", "\r\u{1b}[2A\u{1b}[J"),
            // One row short: the answer stays, and going back erases only the frame.
            ("short", 1, "", "\r\u{1b}[1A\u{1b}[J"),
        ];
        for (row, screen_rows, taken_back, back) in rows {
            let mut screen = Screen::default();
            screen.begin();
            screen.answered("kind", 80);
            screen.answered("refused", 80);
            assert_eq!(screen.take_back(screen_rows), taken_back, "{row}");
            assert_eq!(screen.escape(24, 2), Escape::Back(back.to_owned()), "{row}");
        }
    }

    #[test]
    fn escape_goes_back_only_after_an_answer_in_a_sequence() {
        let mut screen = Screen::default();
        assert_eq!(screen.escape(24, 2), Escape::Cancel);
        screen.answered("outside", 80);
        assert_eq!(screen.escape(24, 2), Escape::Cancel);

        screen.begin();
        assert!(!screen.goes_back());
        assert_eq!(screen.escape(24, 2), Escape::Cancel);
        screen.answered("first", 80);
        assert!(screen.goes_back());
        assert!(matches!(screen.escape(24, 2), Escape::Back(_)));
        screen.answered("again", 80);
        screen.end();
        assert_eq!(screen.escape(24, 2), Escape::Cancel);
    }
}
