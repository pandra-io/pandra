//! Pure state machines for prompts: the list state, which the console's questions and the CLI's
//! terminal prompter share, and the line state of the CLI's line prompt.

use std::fmt;

use pandra_ops::{Choice, Selection, TextCheck};
use zeroize::Zeroizing;

/// What a hidden value's answered summary shows, whatever its length.
pub const HIDDEN_MASK: &str = "********";

/// The room a line buffer starts with, so that a hidden value rarely moves while it is typed.
const ROOM: usize = 4096;

/// A line being typed: its text is held in a wiped buffer that moves into a larger wiped buffer
/// when it grows, so a hidden value leaves no copy behind.
pub struct LinePromptState {
    text: Zeroizing<String>,
}

impl fmt::Debug for LinePromptState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinePromptState").finish_non_exhaustive()
    }
}

impl LinePromptState {
    /// A line that starts with `initial`.
    #[must_use]
    pub fn new(initial: &str) -> Self {
        let mut text = Zeroizing::new(String::with_capacity(ROOM.max(initial.len())));
        text.push_str(initial);
        Self { text }
    }

    /// Appends `c`, moving the text into a buffer twice as large when it has no room left so that
    /// the buffer left behind is wiped rather than freed as it is.
    pub fn push(&mut self, c: char) {
        if self.text.len() + c.len_utf8() > self.text.capacity() {
            let mut larger =
                Zeroizing::new(String::with_capacity((self.text.capacity() * 2).max(ROOM)));
            larger.push_str(&self.text);
            self.text = larger;
        }
        self.text.push(c);
    }

    /// Removes the last character, returning whether one was removed.
    pub fn pop(&mut self) -> bool {
        self.text.pop().is_some()
    }

    /// Clears the text without releasing the wiped buffer.
    pub fn clear(&mut self) {
        self.text.clear();
    }

    /// The text typed so far.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Moves the text out, leaving the line empty.
    #[must_use]
    pub fn take(&mut self) -> String {
        std::mem::take(&mut *self.text)
    }

    /// Validates the text typed (or `default` when the line is empty) against `check`.
    ///
    /// When `default` is taken and passes `check`, it is stored in the line so callers can read or
    /// take the accepted value uniformly.
    ///
    /// # Errors
    ///
    /// Returns the refusal reason from `check` when the value does not pass.
    pub fn submit_text(&mut self, default: Option<&str>, check: &TextCheck) -> Result<(), String> {
        let used_default = default.filter(|_| self.text.is_empty());
        check.check(used_default.unwrap_or(&self.text))?;
        if let Some(default) = used_default {
            self.text.push_str(default);
        }
        Ok(())
    }
}

/// Pure selection, navigation, toggle, and narrowing state for a list prompt.
#[derive(Debug)]
pub struct ListPromptState {
    selection: Selection,
    /// The position in `rows` the cursor is on.
    cursor: usize,
    /// Which rows are checked, one entry per choice.
    checked: Vec<bool>,
    /// The choices currently listed, by index, in order.
    rows: Vec<usize>,
    /// Lowercased joined cells per choice for narrowing.
    haystacks: Vec<String>,
    /// How many of the last choices narrowing keeps whatever is typed.
    kept: usize,
}

impl ListPromptState {
    /// A list of `choices` taking `selection`, starting with `checked` toggled for
    /// [`Selection::Many`] or the cursor on the first valid index of `checked` otherwise, ignoring
    /// out-of-range indices; narrowing keeps its last `kept` choices whatever is typed.
    #[must_use]
    pub fn new(choices: &[Choice], selection: Selection, checked: &[usize], kept: usize) -> Self {
        let len = choices.len();
        let mut cursor = 0;
        let mut toggled = vec![false; len];
        if selection == Selection::Many {
            for &row in checked {
                if let Some(slot) = toggled.get_mut(row) {
                    *slot = true;
                }
            }
        } else if let Some(&row) = checked.first().filter(|&&row| row < len) {
            cursor = row;
        }
        Self {
            selection,
            cursor,
            checked: toggled,
            rows: (0..len).collect(),
            haystacks: choices
                .iter()
                .map(|choice| choice.cells.join(" ").to_lowercase())
                .collect(),
            kept,
        }
    }

    /// The selection mode of the list.
    #[must_use]
    pub const fn selection(&self) -> Selection {
        self.selection
    }

    /// The cursor's position among the currently listed [`rows`](Self::rows).
    #[must_use]
    pub const fn cursor(&self) -> usize {
        self.cursor
    }

    /// Moves the cursor to `index` among the currently listed rows.
    pub const fn set_cursor(&mut self, index: usize) {
        self.cursor = index;
    }

    /// The choice indices currently listed, in order.
    #[must_use]
    pub fn rows(&self) -> &[usize] {
        &self.rows
    }

    /// The choice index the cursor is on, or `None` when no rows are listed.
    #[must_use]
    pub fn selected_row(&self) -> Option<usize> {
        self.rows.get(self.cursor).copied()
    }

    /// Whether `choice` is checked in a [`Selection::Many`] list.
    #[must_use]
    pub fn is_checked(&self, choice: usize) -> bool {
        self.checked.get(choice).copied().unwrap_or(false)
    }

    /// Moves the cursor up by `step` rows, stopping at the first row.
    pub const fn move_up(&mut self, step: usize) {
        self.cursor = self.cursor.saturating_sub(step);
    }

    /// Moves the cursor down by `step` rows, stopping at the last listed row.
    pub fn move_down(&mut self, step: usize) {
        self.cursor = (self.cursor.saturating_add(step)).min(self.rows.len().saturating_sub(1));
    }

    /// Toggles the choice at `position` in [`rows`](Self::rows) when the list is
    /// [`Selection::Many`].
    pub fn toggle_at(&mut self, position: usize) {
        if self.selection == Selection::Many
            && let Some(&row) = self.rows.get(position)
            && let Some(checked) = self.checked.get_mut(row)
        {
            *checked = !*checked;
        }
    }

    /// Toggles the choice under the cursor when the list is [`Selection::Many`].
    pub fn toggle_current(&mut self) {
        self.toggle_at(self.cursor);
    }

    /// The indices of all checked choices, in order.
    #[must_use]
    pub fn selected_many(&self) -> Vec<usize> {
        (0..self.checked.len())
            .filter(|&row| self.checked[row])
            .collect()
    }

    /// Lists the rows that contain every whitespace-separated word in `query` (case-insensitive),
    /// then the last `kept` rows whatever `query` holds, resetting the cursor to the first listed
    /// row.
    pub fn narrow(&mut self, query: &str) {
        let query = query.to_lowercase();
        let words: Vec<&str> = query.split_whitespace().collect();
        let marked = self.haystacks.len().saturating_sub(self.kept);
        self.rows = (0..self.haystacks.len())
            .filter(|&row| {
                row >= marked || words.iter().all(|word| self.haystacks[row].contains(word))
            })
            .collect();
        self.cursor = 0;
    }

    /// Restores every choice to the list and keeps the previously selected choice under the
    /// cursor, or falls back to the first row when no choice was selected.
    pub fn clear_filter_keeping_selection(&mut self) {
        let selected = self.selected_row();
        self.rows = (0..self.haystacks.len()).collect();
        self.cursor = selected.unwrap_or_default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marked_rows_stay_whatever_is_typed() {
        let choices: Vec<Choice> = ["gpt-6", "gpt-6-mini", "+ fast", "+ Type a model name"]
            .iter()
            .map(|cell| Choice {
                cells: vec![(*cell).to_owned()],
            })
            .collect();
        // `narrowed` also leaves out `+ fast`, a value that starts with `+ `.
        let rows: [(&str, usize, &str, &[usize]); 3] = [
            ("narrowed", 1, "mini", &[1, 3]),
            ("nothing_matches", 1, "zzz", &[3]),
            ("none_kept", 0, "zzz", &[]),
        ];
        for (name, kept, query, listed) in rows {
            let mut state = ListPromptState::new(&choices, Selection::Narrowed, &[], kept);
            state.narrow(query);
            assert_eq!(state.rows(), listed, "{name}");
        }
    }

    #[test]
    fn line_prompt_state_debug_redacts_its_text() {
        let state = LinePromptState::new("top-secret-token");
        let debug = format!("{state:?}");
        assert!(!debug.contains("top-secret-token"), "{debug}");
    }

    #[test]
    fn line_prompt_state_grows_through_wiped_buffer() {
        let mut state = LinePromptState::new("");
        assert_eq!(state.text.capacity(), 4096);
        // After taking the text, capacity is 0; pushing a character must allocate a fresh wiped
        // buffer of at least 4096 bytes rather than relying on ordinary String::push growth.
        let _ = state.take();
        assert_eq!(state.text.capacity(), 0);
        state.push('x');
        assert!(
            state.text.capacity() >= 4096,
            "expected wiped-buffer growth to at least 4096 bytes, got {}",
            state.text.capacity()
        );
        // Pushing past capacity doubles into a new wiped buffer and keeps all bytes intact.
        for _ in 1..4096 {
            state.push('a');
        }
        assert_eq!(state.text.len(), 4096);
        state.push('z');
        assert!(state.text.capacity() >= 8192);
        assert_eq!(state.as_str().len(), 4097);
        assert!(state.as_str().starts_with('x'));
        assert!(state.as_str().ends_with('z'));
    }
}
