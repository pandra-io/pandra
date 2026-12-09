//! A list of rows drawn as wrapped lines, a row taller than the pane scrolled a line at a time:
//! the selection and the scroll of an agent's pane, which draws its rows' lines itself.

use std::cell::{Cell, RefCell};

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use crate::mouse::Click;
use crate::paging::{Paging, paging};
use crate::panes::Step;
use crate::style::Styles;

#[cfg(test)]
mod tests;

/// The selection and the scroll of rows drawn as lines.
#[derive(Debug)]
pub(crate) struct RowView {
    /// The selected row, which the view keeps in sight, clamped to the rows as it is drawn.
    selected: Cell<usize>,
    /// The first line in sight, and the lines of the last frame, a page.
    top: Cell<usize>,
    page: Cell<usize>,
    /// The row each line of the last frame belongs to, which a key and a click read.
    owners: RefCell<Vec<usize>>,
}

impl Default for RowView {
    fn default() -> Self {
        Self {
            selected: Cell::new(0),
            top: Cell::new(0),
            page: Cell::new(1),
            owners: RefCell::new(Vec::new()),
        }
    }
}

impl RowView {
    /// The selected row.
    pub(crate) fn selected(&self) -> usize {
        self.selected.get()
    }

    /// Selects `row`, which the next frame keeps in sight.
    pub(crate) fn select(&self, row: usize) {
        self.selected.set(row);
    }

    /// Draws `lines`, which `owners` gives the row of, each of `rows` rows: the selected row's
    /// lines marked with `styles.selected` and kept in sight, its first line when it is taller
    /// than the area.
    pub(crate) fn draw(
        &self,
        frame: &mut Frame<'_>,
        area: Rect,
        mut lines: Vec<Line<'static>>,
        owners: Vec<usize>,
        rows: usize,
        styles: &Styles,
    ) {
        let page = usize::from(area.height).max(1);
        self.page.set(page);
        let selected = self.selected.get().min(rows.saturating_sub(1));
        self.selected.set(selected);
        let first = owners.iter().position(|&row| row == selected);
        let last = owners.iter().rposition(|&row| row == selected);
        let mut top = self.top.get();
        if let (Some(first), Some(last)) = (first, last) {
            for line in &mut lines[first..=last] {
                line.style = line.style.patch(styles.selected);
            }
            top = in_sight(top, first, last, page);
        }
        let top = top.min(lines.len().saturating_sub(page));
        self.top.set(top);
        *self.owners.borrow_mut() = owners;
        let shown: Vec<Line<'static>> = lines.into_iter().skip(top).collect();
        frame.render_widget(Paragraph::new(shown).style(Style::new()), area);
    }

    /// Moves among `rows` rows on the arrows, the page keys, Home, and End, a row `skipped` names
    /// passed over; whether the key was one of them.
    pub(crate) fn handle(
        &self,
        key: KeyEvent,
        rows: usize,
        skipped: impl Fn(usize) -> bool,
    ) -> bool {
        let (step, times) = match (paging(key), key.code) {
            (Some(Paging::Up(amount)), _) => (Step::Previous, amount.rows(self.page.get())),
            (Some(Paging::Down(amount)), _) => (Step::Next, amount.rows(self.page.get())),
            (None, KeyCode::Up | KeyCode::Char('k')) => (Step::Previous, 1),
            (None, KeyCode::Down | KeyCode::Char('j')) => (Step::Next, 1),
            (None, KeyCode::Home) => {
                self.selected.set(0);
                self.top.set(0);
                return true;
            }
            (None, KeyCode::End) => {
                // The last row and page as the next frame draws them, so a key taken before that
                // frame moves on from them; when the last frame drew no such row, as while the
                // rows load, the next frame clamps both to the rows it draws.
                let last = rows.saturating_sub(1);
                let owners = self.owners.borrow();
                let first = owners.iter().position(|&row| row == last);
                let end = owners.iter().rposition(|&row| row == last);
                let (selected, top) = match (first, end) {
                    (Some(first), Some(end)) => (
                        last,
                        in_sight(usize::MAX, first, end, self.page.get())
                            .min(owners.len().saturating_sub(self.page.get())),
                    ),
                    _ => (usize::MAX, usize::MAX),
                };
                self.selected.set(selected);
                self.top.set(top);
                return true;
            }
            _ => return false,
        };
        for _ in 0..times {
            self.step(step, rows, &skipped);
        }
        true
    }

    /// Selects the row under a click at `column` and `row` of `area`.
    pub(crate) fn click(&self, area: Rect, column: u16, row: u16) -> Click {
        if !area.contains(Position::new(column, row)) {
            return Click::Missed;
        }
        let line = self.top.get() + usize::from(row - area.y);
        let Some(&at) = self.owners.borrow().get(line) else {
            return Click::Missed;
        };
        if at == self.selected.get() {
            return Click::OnSelected;
        }
        self.selected.set(at);
        Click::Selected
    }

    /// Moves a line or a row: through a row taller than the pane a line at a time, so each of its
    /// lines comes in sight, else to the next or previous row.
    fn step(&self, step: Step, rows: usize, skipped: &impl Fn(usize) -> bool) {
        let (top, page, selected) = (self.top.get(), self.page.get(), self.selected.get());
        let owners = self.owners.borrow();
        let first = owners.iter().position(|&row| row == selected);
        let last = owners.iter().rposition(|&row| row == selected);
        match (step, first, last) {
            (Step::Next, _, Some(last)) if last >= top + page => self.top.set(top + 1),
            (Step::Previous, Some(first), _) if first < top => self.top.set(top - 1),
            _ => {
                let to = self.moved(step, rows, skipped);
                self.selected.set(to);
                // In sight as the next frame draws it, so the next step of keys taken between two
                // frames moves on from it.
                let first = owners.iter().position(|&row| row == to);
                let last = owners.iter().rposition(|&row| row == to);
                if let (Some(first), Some(last)) = (first, last) {
                    self.top.set(in_sight(top, first, last, page));
                }
            }
        }
    }

    /// The row after or before the selected one among `rows`, as `step` says, a skipped row
    /// passed over.
    fn moved(&self, step: Step, rows: usize, skipped: &impl Fn(usize) -> bool) -> usize {
        let at = self.selected.get().min(rows.saturating_sub(1));
        let next = match step {
            Step::Next => (at + 1..rows).find(|&row| !skipped(row)),
            Step::Previous => (0..at).rev().find(|&row| !skipped(row)),
        };
        next.unwrap_or(at)
    }
}

/// The first line in sight of `page` lines, from `top`, that keeps a row of the lines `first` to
/// `last` in sight: whole, or a row taller than the page within it.
fn in_sight(top: usize, first: usize, last: usize, page: usize) -> usize {
    if last + 1 - first <= page {
        top.min(first).max((last + 1).saturating_sub(page))
    } else {
        top.clamp(first, last + 1 - page)
    }
}
