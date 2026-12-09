//! Shared scroll, modal-framing, error-item, and job-output helpers used by the console's screens.

use std::cell::Cell;

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::{Paragraph, Wrap};

use crate::frame::question_below;
use crate::item::Item;
use crate::jobs::JobOutput;
use crate::list::{Table, paragraph_height};
use crate::mouse::Wheel;
use crate::paging::{Paging, paging};
use crate::style::Styles;
use crate::widgets::question::zones::Checklist;

/// The `Item::Error` a panel hands to the main pane when its last load failed.
pub(super) fn error_item(table: &Table) -> Option<Item> {
    table.failure().map(|lines| Item::Error {
        title: "error".to_owned(),
        error: lines.clone(),
    })
}

/// Vertical scroll offset of a text or modal body, clamped to its last page as it is drawn and as
/// it moves, and the height and the last page's offset of the last frame.
#[derive(Debug)]
pub(super) struct Scroll {
    offset: Cell<usize>,
    page: Cell<usize>,
    last: Cell<usize>,
}

impl Default for Scroll {
    fn default() -> Self {
        Self {
            offset: Cell::new(0),
            page: Cell::new(1),
            // Unknown until the first frame, which clamps.
            last: Cell::new(usize::MAX),
        }
    }
}

impl Scroll {
    /// Resets the scroll offset to the top, for another text, whose last page the next frame
    /// finds.
    pub(super) fn reset(&self) {
        self.offset.set(0);
        self.last.set(usize::MAX);
    }

    /// Clamps the offset so the last of `rows` stays visible in `height` rows, returning it, and
    /// keeps `height` as the page the paging keys move by.
    pub(super) fn clamp(&self, rows: usize, height: u16) -> usize {
        self.page.set(usize::from(height).max(1));
        let last = rows.saturating_sub(usize::from(height));
        self.last.set(last);
        let clamped = self.offset.get().min(last);
        self.offset.set(clamped);
        clamped
    }

    /// Scrolls two lines for a mouse wheel turn.
    pub(super) fn wheel(&self, wheel: Wheel) {
        let scroll = self.offset.get();
        self.move_to(match wheel {
            Wheel::Up => scroll.saturating_sub(2),
            Wheel::Down => scroll.saturating_add(2),
        });
    }

    /// Handles `↑`/`↓`/`j`/`k` and the paging keys, returning whether the key was taken.
    pub(super) fn handle_keys(&self, key: KeyEvent) -> bool {
        let offset = self.offset.get();
        if let Some(paging) = paging(key) {
            self.move_to(match paging {
                Paging::Down(amount) => offset.saturating_add(amount.rows(self.page.get())),
                Paging::Up(amount) => offset.saturating_sub(amount.rows(self.page.get())),
            });
            return true;
        }
        match key.code {
            KeyCode::Down | KeyCode::Char('j') => {
                self.move_to(offset.saturating_add(1));
                true
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.move_to(offset.saturating_sub(1));
                true
            }
            _ => false,
        }
    }

    /// Handles `PageUp`/`PageDown` only, for screens whose arrow keys move choices, such as a
    /// confirmation, whose Ctrl-D cancels, and the check before a run.
    pub(super) fn handle_page(&self, key: KeyEvent) -> bool {
        matches!(key.code, KeyCode::PageUp | KeyCode::PageDown) && self.handle_keys(key)
    }

    /// Moves to `offset`, at most the last frame's last page, so keys taken between two frames
    /// land where they land one frame at a time.
    fn move_to(&self, offset: usize) {
        self.offset.set(offset.min(self.last.get()));
    }

    /// Draws pre-wrapped `lines` into `area`, copying only the lines in sight.
    pub(super) fn draw_lines(&self, frame: &mut Frame<'_>, area: Rect, lines: &[Line<'static>]) {
        let scroll = self.clamp(lines.len(), area.height);
        let shown: Vec<Line<'static>> = lines
            .iter()
            .skip(scroll)
            .take(usize::from(area.height))
            .cloned()
            .collect();
        frame.render_widget(Paragraph::new(shown), area);
    }

    /// Draws pre-wrapped `lines` as a scrolled paragraph inside `area`.
    pub(super) fn draw_paragraph(&self, frame: &mut Frame<'_>, area: Rect, lines: Vec<Line<'_>>) {
        let scroll = u16::try_from(self.clamp(lines.len(), area.height)).unwrap_or(u16::MAX);
        frame.render_widget(Paragraph::new(lines).scroll((scroll, 0)), area);
    }

    /// Draws wrapping `lines` as a scrolled paragraph inside `area`.
    pub(super) fn draw_wrapped(&self, frame: &mut Frame<'_>, area: Rect, lines: Vec<Line<'_>>) {
        let rows = paragraph_height(lines.clone(), area.width);
        let scroll = u16::try_from(self.clamp(rows, area.height)).unwrap_or(u16::MAX);
        let paragraph = Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((scroll, 0));
        frame.render_widget(paragraph, area);
    }
}

/// Draws an optional `checklist` above and an optional `question` below a modal's scrollable
/// body, returning the remaining area for the body.
pub(super) fn modal_body(
    frame: &mut Frame<'_>,
    mut area: Rect,
    checklist: Option<&Checklist>,
    question: Option<Vec<Line<'static>>>,
    styles: &Styles,
) -> Rect {
    if let Some(checklist) = checklist {
        // The body keeps at least one scrollable row above the question and its rule.
        let asked = question.as_ref().map_or(0, |lines| lines.len() + 1);
        area = checklist.draw_above(frame, area, asked + 1, styles);
    }
    question.map_or(area, |question| {
        question_below(frame, area, question, styles)
    })
}

/// Total height of a modal with an optional `checklist`, `body_rows` of body text, and an
/// optional `question` (including its rule row).
pub(super) fn modal_height(
    checklist: Option<&Checklist>,
    body_rows: usize,
    question: Option<&[Line<'static>]>,
) -> usize {
    let checklist = checklist.map_or(0, Checklist::height);
    let question = question.map_or(0, |lines| lines.len() + 1);
    checklist + body_rows + question
}

/// Extracts a job payload of type `T` from `output`, returning the untouched `JobOutput` when it
/// holds a different type or an error.
pub(super) fn take_output<T: 'static>(output: JobOutput) -> Result<T, JobOutput> {
    match output {
        Ok(value) => value.downcast::<T>().map(|boxed| *boxed).map_err(Ok),
        Err(error) => Err(Err(error)),
    }
}
