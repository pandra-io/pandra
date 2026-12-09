//! The pop-up of an agent's whole instructions or prompt, opened from a row of its package that
//! says what the text leaves out.

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use pandra_package::{Escaped, needs_escape};
use ratatui::Frame;
use ratatui::buffer::CellWidth;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use unicode_segmentation::UnicodeSegmentation;

use crate::jobs::{Job, JobOutput};
use crate::mouse::Wheel;
use crate::paging::{Paging, paging};
use crate::screen::{Action, KeyHint, Screen};
use crate::screens::package::Whole;
use crate::style::Styles;
use crate::text::{BREAK_SPACES, Naming, width};

#[cfg(test)]
mod tests;

/// The most lines the pop-up's height counts, more than a terminal has rows: a longer text fills
/// the pop-up, and the lines past it are found as the text scrolls.
const TALLEST: usize = 1_000;

/// The bytes a line holds at most for each of its cells, so characters that take no cell, such as
/// combining marks, cannot pile into one line.
const BYTES_PER_CELL: usize = 16;

/// A text shown whole, each line escaped and wrapped between words, scrolled by the keys.
pub(crate) struct TextScreen {
    title: Naming,
    text: Arc<str>,
    /// Where the wrapped lines start, found only as far as the pop-up's height or the scroll has
    /// looked, so what it keeps grows with what the user scrolled past, not with the text.
    starts: RefCell<Starts>,
    /// The first line in sight, clamped to the last page as it is drawn, and the page.
    top: Cell<usize>,
    page: Cell<usize>,
}

/// The byte each wrapped line found so far starts at, for one width.
#[derive(Default)]
struct Starts {
    width: usize,
    lines: Vec<usize>,
}

impl TextScreen {
    /// The pop-up of `whole`, titled `Instructions of NAME` or `Prompt of NAME` with `name`, the
    /// agent's short name, already escaped.
    pub(crate) fn new(whole: &Whole, name: &str) -> Self {
        Self {
            title: Naming::new(&format!("{} of ", whole.title), name, ""),
            text: Arc::clone(&whole.text),
            starts: RefCell::new(Starts::default()),
            top: Cell::new(0),
            page: Cell::new(1),
        }
    }

    /// Finds the lines again from the start for a new width, the top kept on the line that holds
    /// its first byte.
    fn rewrap(&self, width: u16) {
        let columns = usize::from(width).max(1);
        let mut starts = self.starts.borrow_mut();
        if starts.width == columns {
            return;
        }
        let top = starts.lines.get(self.top.get()).or(starts.lines.last());
        let byte = top.copied().unwrap_or(0);
        let mut lines = vec![0];
        loop {
            let (_, next) = wrapped(&self.text, lines[lines.len() - 1], columns);
            if next > byte || next >= self.text.len() {
                break;
            }
            lines.push(next);
        }
        self.top.set(lines.len() - 1);
        *starts = Starts {
            width: columns,
            lines,
        };
    }

    /// How many lines the text takes at `width` columns, counted up to `wanted`.
    fn found(&self, width: u16, wanted: usize) -> usize {
        self.rewrap(width);
        let mut starts = self.starts.borrow_mut();
        let columns = starts.width;
        while starts.lines.len() < wanted {
            let last = starts.lines[starts.lines.len() - 1];
            let (_, next) = wrapped(&self.text, last, columns);
            if next >= self.text.len() {
                break;
            }
            starts.lines.push(next);
        }
        // An empty text has no line.
        if self.text.is_empty() {
            return 0;
        }
        starts.lines.len().min(wanted)
    }
}

/// The line of `text` that starts at the byte `start`, wrapped to `columns` cells as it is drawn
/// escaped: where its shown text ends, and where the next line starts. A line breaks at a line
/// feed, or at the last spaces within the cells or before the word that passes them: a run of at
/// most two is dropped, with a line feed right after it, and a longer one starts the next line. A word wider than a line is cut between
/// graphemes, and a grapheme whose escape is wider than a line takes one of its own, which the
/// pane clips. A call reads at most `BYTES_PER_CELL` bytes for each column, and a line holding
/// that many is cut there.
fn wrapped(text: &str, start: usize, columns: usize) -> (usize, usize) {
    let mut window = text
        .len()
        .min(start.saturating_add(columns * BYTES_PER_CELL));
    while !text.is_char_boundary(window) {
        window -= 1;
    }
    let mut used = 0;
    // The start of the spaces being read and how many they are, and the last place a word
    // started after spaces.
    let mut gap: Option<(usize, usize)> = None;
    let mut word: Option<(usize, usize)> = None;
    for (offset, grapheme) in text[start..window].grapheme_indices(true) {
        let at = start + offset;
        if matches!(grapheme, "\n" | "\r\n") {
            return (at, at + grapheme.len());
        }
        let space = grapheme.chars().all(is_space);
        let cells = if grapheme.chars().any(needs_escape) {
            width(&Escaped(grapheme).to_string())
        } else {
            usize::from(grapheme.cell_width())
        };
        if space {
            let (from, count) = gap.unwrap_or((at, 0));
            gap = Some((from, count + 1));
        } else if let Some((from, count)) = gap.take()
            && from > start
        {
            // A break before this word drops a short run of spaces, and a longer one, such as
            // alignment, starts the next line.
            word = Some(if count <= BREAK_SPACES {
                (from, at)
            } else {
                (from, from)
            });
        }
        if used + cells <= columns || at == start {
            used += cells;
            continue;
        }
        if let (true, Some((from, count))) = (space, gap) {
            let after = &text[at..];
            let ahead: Vec<(usize, char)> = after
                .char_indices()
                .take(BREAK_SPACES + 1)
                .take_while(|&(_, c)| is_space(c))
                .collect();
            if count - 1 + ahead.len() <= BREAK_SPACES {
                let next = at + ahead.last().map_or(0, |&(offset, c)| offset + c.len_utf8());
                let feed = ["\r\n", "\n"]
                    .into_iter()
                    .find(|feed| text[next..].starts_with(feed))
                    .map_or(0, str::len);
                return (from, next + feed);
            }
            // A longer run, such as alignment, starts the next line whole when the line holds
            // text before it.
            return if from > start { (from, from) } else { (at, at) };
        }
        return word.unwrap_or((at, at));
    }
    (window, window)
}

/// Whether `c` is a space a terminal draws, which a line may break at: a whitespace character
/// shown as it is, not escaped as a line feed or a tab is.
fn is_space(c: char) -> bool {
    c.is_whitespace() && !needs_escape(c)
}

impl Screen for TextScreen {
    fn title(&self) -> Naming {
        self.title.clone()
    }

    fn keys(&self) -> Vec<KeyHint> {
        vec![KeyHint::new(
            "↑↓",
            "scroll",
            "Scroll",
            "Moves the text a line, or a page with PgUp and PgDn.",
        )]
    }

    fn height(&self, width: u16, _styles: &Styles) -> usize {
        self.found(width, TALLEST)
    }

    fn draw(&self, frame: &mut Frame<'_>, area: Rect, _styles: &Styles) {
        let page = usize::from(area.height).max(1);
        self.page.set(page);
        self.rewrap(area.width);
        let total = self.found(area.width, self.top.get().saturating_add(page));
        let top = self.top.get().min(total.saturating_sub(page));
        self.top.set(top);
        let starts = self.starts.borrow();
        let shown: Vec<Line<'static>> = starts.lines[top..total]
            .iter()
            .map(|&start| {
                let (end, _) = wrapped(&self.text, start, starts.width);
                Line::raw(Escaped(&self.text[start..end]).to_string())
            })
            .collect();
        frame.render_widget(Paragraph::new(shown), area);
    }

    fn wheel(&mut self, wheel: Wheel) {
        // A text scrolls two lines.
        for _ in 0..2 {
            let _ = self.handle(wheel.key());
        }
    }

    fn handle(&mut self, key: KeyEvent) -> Action {
        let (top, page) = (self.top.get(), self.page.get());
        let top = match (paging(key), key.code) {
            (Some(Paging::Down(amount)), _) => top.saturating_add(amount.rows(page)),
            (Some(Paging::Up(amount)), _) => top.saturating_sub(amount.rows(page)),
            (None, KeyCode::Down | KeyCode::Char('j')) => top.saturating_add(1),
            (None, KeyCode::Up | KeyCode::Char('k')) => top.saturating_sub(1),
            _ => return Action::None,
        };
        // Clamped to the last page at the last frame's width, as it is drawn, so keys taken between
        // two frames land where they land one frame at a time.
        let width = self.starts.borrow().width;
        let top = match u16::try_from(width) {
            Ok(width) if width > 0 => {
                let total = self.found(width, top.saturating_add(page));
                top.min(total.saturating_sub(page))
            }
            _ => top,
        };
        self.top.set(top);
        Action::None
    }

    fn loaded(&mut self, _output: JobOutput) {}

    fn reload(&self) -> Option<Job> {
        None
    }
}
