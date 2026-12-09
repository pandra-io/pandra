//! A text being typed, with the cursor that typing goes in at: a
//! field's answer, a hidden value, or the words that narrow a list. The keys are those of
//! Codex's composer (`codex-rs/tui/src/bottom_pane/textarea.rs`), moving by what the terminal
//! draws as one character, a grapheme, except that Ctrl-U clears the whole text. A field's rows
//! wrap between characters, as a terminal wraps inquire's and clack's line, and give the cell the
//! terminal's cursor stands on.

use std::fmt;

use pandra_package::Escaped;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};
use zeroize::Zeroizing;

#[cfg(test)]
mod tests;

/// The room a typed text starts with, so that a hidden value rarely moves while it is typed.
const ROOM: usize = 256;

/// A text being typed and its cursor. It may hold a hidden value, so its buffer is wiped when
/// dropped or outgrown, and its `Debug` prints none of it.
#[derive(Default)]
pub(crate) struct Typed {
    text: Zeroizing<String>,
    /// The cursor, a byte offset on a grapheme's boundary.
    at: usize,
}

/// What a key did to a [`Typed`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Edit {
    /// The text changed.
    Changed,
    /// Only the cursor moved, or the key, such as ← at the start, did nothing it takes.
    Moved,
    /// The key is not one that edits a text.
    Ignored,
}

impl fmt::Debug for Typed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Typed")
            .field("chars", &self.text.chars().count())
            .field("at", &self.at)
            .finish()
    }
}

impl Typed {
    /// `initial` with the cursor after it, as a field starts.
    pub(crate) fn new(initial: &str) -> Self {
        let mut text = Zeroizing::new(String::with_capacity(ROOM.max(initial.len())));
        text.push_str(initial);
        Self {
            at: text.len(),
            text,
        }
    }

    /// The whole text.
    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    /// The text before the cursor.
    pub(crate) fn before(&self) -> &str {
        &self.text[..self.at]
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Takes `key`: ←, →, Home, End, Ctrl-A, and Ctrl-E move the cursor, Backspace and Delete
    /// delete the grapheme before or after it, Ctrl-U clears the text, and a character goes in at
    /// the cursor; any other key, Enter and Escape included, is left to the caller.
    pub(crate) fn edit(&mut self, key: KeyEvent) -> Edit {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Left => self.at = self.previous(),
            KeyCode::Right => self.at = self.next(),
            KeyCode::Home => self.at = 0,
            KeyCode::Char('a') if control => self.at = 0,
            KeyCode::End => self.at = self.text.len(),
            KeyCode::Char('e') if control => self.at = self.text.len(),
            KeyCode::Char('u') if control => {
                self.text.clear();
                self.at = 0;
                return Edit::Changed;
            }
            KeyCode::Backspace => {
                let start = self.previous();
                return self.delete(start, self.at);
            }
            KeyCode::Delete => return self.delete(self.at, self.next()),
            KeyCode::Char(c) if !control => {
                self.insert(c);
                self.snap();
                return Edit::Changed;
            }
            _ => return Edit::Ignored,
        }
        Edit::Moved
    }

    /// Puts the characters of `text` that are not control characters in at the cursor.
    pub(crate) fn paste(&mut self, text: &str) -> Edit {
        let before = self.text.len();
        for c in text.chars().filter(|c| !c.is_control()) {
            self.insert(c);
        }
        self.snap();
        if self.text.len() == before {
            Edit::Moved
        } else {
            Edit::Changed
        }
    }

    /// The field's row of it after `mark`, in `style`: the text escaped, whole, or a `*` for each
    /// grapheme of a hidden value, with the cursor's place in what is shown.
    pub(crate) fn row(&self, mark: Span<'static>, shown: Shown, style: Style) -> FieldRow {
        let (shown, at) = match shown {
            Shown::Escaped => (
                Escaped(self.text()).to_string(),
                Escaped(self.before()).to_string().len(),
            ),
            Shown::Masked => (
                "*".repeat(self.text.graphemes(true).count()),
                self.before().graphemes(true).count(),
            ),
        };
        FieldRow {
            mark,
            shown,
            style,
            at,
            placeholder: None,
        }
    }

    /// Moves the text out, so a hidden value's bytes reach the caller without a copy, and leaves
    /// it empty.
    pub(crate) fn take(&mut self) -> String {
        self.at = 0;
        std::mem::take(&mut *self.text)
    }

    /// Puts `c` in at the cursor, moving the text to a larger buffer, and wiping the old one, when
    /// it is full, so a hidden value leaves no copy behind.
    fn insert(&mut self, c: char) {
        if self.text.len() + c.len_utf8() > self.text.capacity() {
            let mut larger =
                Zeroizing::new(String::with_capacity((self.text.capacity() * 2).max(ROOM)));
            larger.push_str(&self.text);
            self.text = larger;
        }
        self.text.insert(self.at, c);
        self.at += c.len_utf8();
    }

    /// Deletes the bytes from `start` to `end`, the edges of graphemes.
    fn delete(&mut self, start: usize, end: usize) -> Edit {
        if start == end {
            return Edit::Moved;
        }
        // In place, so the buffer that may hold a hidden value never moves.
        self.text.replace_range(start..end, "");
        self.at = start;
        self.snap();
        Edit::Changed
    }

    /// Moves the cursor to the end of the grapheme it stands inside, which an edit can make by
    /// joining the characters around it, such as two regional indicators into a flag.
    fn snap(&mut self) {
        let mut cursor = GraphemeCursor::new(self.at, self.text.len(), true);
        // The whole text is given, so the cursor never asks for more.
        if cursor.is_boundary(&self.text, 0) == Ok(false)
            && let Ok(Some(end)) = cursor.next_boundary(&self.text, 0)
        {
            self.at = end;
        }
    }

    /// Where the grapheme before the cursor starts, or the start of the text.
    fn previous(&self) -> usize {
        self.text[..self.at]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(start, _)| start)
    }

    /// Where the grapheme after the cursor ends, or the end of the text.
    fn next(&self) -> usize {
        self.text[self.at..]
            .graphemes(true)
            .next()
            .map_or(self.at, |grapheme| self.at + grapheme.len())
    }
}

/// How a field shows its text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Shown {
    /// Escaped, as every text of a pop-up is, and whole.
    Escaped,
    /// A `*` for each grapheme, for a hidden value.
    Masked,
}

/// A field as it is shown: its mark, then its text in `style`, and the cursor's byte in that text.
#[derive(Debug)]
pub(crate) struct FieldRow {
    pub(crate) mark: Span<'static>,
    pub(crate) shown: String,
    pub(crate) style: Style,
    pub(crate) at: usize,
    /// What an empty answer means, shown after the mark while the text is empty, the cursor
    /// before it.
    pub(crate) placeholder: Option<Span<'static>>,
}

impl FieldRow {
    /// Its rows within `width` columns, and the cursor's row and column, its mark included: the
    /// mark, then the text cut between graphemes and never between words, every space kept, each
    /// later row under the text's start. A grapheme that does not fit the rest of a row starts the
    /// next. The cursor stands on the first grapheme at or after its byte, or after the last,
    /// on one more row when the last is full, as a terminal's line wraps.
    pub(crate) fn rows(&self, width: usize) -> (Vec<Line<'static>>, (usize, usize)) {
        let lead = crate::text::width(&self.mark.content);
        let room = width.saturating_sub(lead).max(1);
        let mut texts = Vec::new();
        let mut text = String::new();
        let mut used = 0;
        let mut cursor = None;
        for (start, grapheme) in self.shown.grapheme_indices(true) {
            let columns = crate::text::width(grapheme);
            if used > 0 && used + columns > room {
                texts.push(std::mem::take(&mut text));
                used = 0;
            }
            if cursor.is_none() && start >= self.at {
                cursor = Some((texts.len(), lead + used));
            }
            text.push_str(grapheme);
            used += columns;
        }
        texts.push(text);
        let cursor = cursor.unwrap_or_else(|| {
            if used >= room {
                texts.push(String::new());
                (texts.len() - 1, lead)
            } else {
                (texts.len() - 1, lead + used)
            }
        });
        let indent = " ".repeat(lead);
        let rows = texts
            .into_iter()
            .enumerate()
            .map(|(index, text)| {
                let first = if index == 0 {
                    self.mark.clone()
                } else {
                    Span::raw(indent.clone())
                };
                Line::from(vec![first, Span::styled(text, self.style)])
            })
            .collect();
        let rows = match (&self.placeholder, self.shown.is_empty()) {
            (Some(placeholder), true) => {
                vec![Line::from(vec![self.mark.clone(), placeholder.clone()])]
            }
            _ => rows,
        };
        (rows, cursor)
    }
}
