//! A [`Table`] whose rows wrap between words, each row as tall as its lines, as an error pop-up
//! wraps its message.

use std::cell::RefCell;

use ratatui::Frame;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::{Rows, Shown, Table};
use crate::style::{Styles, Tone};
use crate::text;
use crate::widgets::viewport::Keep;

/// The lines of a wrapped table's rows, and what they were wrapped for.
#[derive(Debug, Default)]
struct Lines {
    /// The columns the rows were wrapped to.
    width: usize,
    /// The links of the rows, whose underline the lines hold.
    links: Vec<bool>,
    /// Each row's lines, by the row's index among all rows.
    rows: Vec<Vec<Line<'static>>>,
}

/// What a wrapped table keeps between frames.
#[derive(Debug, Default)]
pub(super) struct Wrap {
    /// The column given to [`Table::wrapped_under`], which `wrap_rows` caps at half the table's
    /// width for each line after a row's first; any but 0 also wraps between characters.
    under: usize,
    /// Each row's lines, so a frame wraps them again only when the rows, their links, or the
    /// width change.
    lines: RefCell<Lines>,
    /// The row, by its index among all rows, whose lines are scrolled past while it is selected and
    /// taller than the table, and how many; any other row shows from its first line.
    within: (usize, usize),
}

impl Wrap {
    /// Drops the wrapped lines and the scroll of rows that were replaced by other rows.
    pub(super) fn forget(&mut self) {
        self.lines.get_mut().rows.clear();
        self.within = (0, 0);
    }

    /// The lines of the row `index` scrolled past.
    fn within(&self, index: usize) -> usize {
        if self.within.0 == index {
            self.within.1
        } else {
            0
        }
    }
}

impl Table {
    /// Wraps each row between words within the table's width, each row as tall as its lines, so
    /// that a long message shows whole, the first line of a numbered row keeping its mark and
    /// number; a row of several cells wraps as its cells two spaces apart. Down and Up scroll the
    /// lines of a selected row taller than the table before they move to another row.
    pub(crate) fn wrapped(&mut self) {
        self.wrap = Some(Wrap::default());
    }

    /// Wraps each row as [`Table::wrapped`] does, but between characters, every space kept, and
    /// each line after a row's first starting at `column`, or at half the table's width when that
    /// is less, so that a value goes on under its column, as it is, and a long label, such as a
    /// variable's name, leaves room for its value.
    pub(crate) fn wrapped_under(&mut self, column: usize) {
        self.wrap = Some(Wrap {
            under: column,
            ..Wrap::default()
        });
    }

    /// The columns of a numbered row's mark and number among `kept` rows, before its text.
    fn number_width(&self, kept: usize) -> usize {
        if self.numbered {
            kept.to_string().len() + 4
        } else {
            0
        }
    }

    /// The lines the row `index` took on the last frame, which wrapped it.
    fn wrapped_height(&self, index: usize) -> Option<usize> {
        let wrap = self.wrap.as_ref()?;
        wrap.lines.borrow().rows.get(index).map(Vec::len)
    }

    /// Takes Down or Up on a selected row taller than the table, while lines of it are out of
    /// sight in that direction: scrolls them a line; returns whether it took the key.
    pub(super) fn scroll_within(&mut self, code: KeyCode) -> bool {
        let page = self.page.get();
        let Some(index) = self.selected().filter(|_| !self.typing) else {
            return false;
        };
        let (Some(height), Some(wrap)) = (self.wrapped_height(index), &mut self.wrap) else {
            return false;
        };
        let within = wrap.within(index);
        let scrolled = match code {
            KeyCode::Down | KeyCode::Char('j') if within + page < height => within + 1,
            KeyCode::Up | KeyCode::Char('k') if within > 0 => within - 1,
            _ => return false,
        };
        wrap.within = (index, scrolled);
        true
    }

    /// The index among all rows of the row the last frame drew on its `line`, counted from the
    /// first line of the rows the filter keeps.
    pub(super) fn wrapped_row_at(&self, line: usize) -> Option<usize> {
        let mut end = 0;
        self.kept().iter().copied().find(|&index| {
            end += self.wrapped_height(index).unwrap_or(1);
            line < end
        })
    }

    /// Draws the rows the filter keeps in `area`, wrapped, the selected row in sight: whole, or
    /// from its scrolled line when it is taller than the table. Only the lines in sight are built.
    pub(super) fn draw_wrapped(
        &self,
        frame: &mut Frame<'_>,
        area: Rect,
        rows: &Rows,
        styles: &Styles,
    ) {
        let Some(wrap) = &self.wrap else {
            return;
        };
        let indices = self.kept();
        let lead = self.number_width(indices.len());
        let mut body = area;
        if !self.header.is_empty() {
            let heading = Line::styled(self.header.join("  "), styles.heading);
            frame.render_widget(heading, Rect { height: 1, ..area });
            body.y = body.y.saturating_add(1);
            body.height = body.height.saturating_sub(1);
        }
        let width = usize::from(area.width).saturating_sub(lead);
        let mut cached = wrap.lines.borrow_mut();
        self.wrap_rows(&mut cached, rows, width, styles);
        let lines = &cached.rows;
        let heights: Vec<usize> = indices.iter().map(|&index| lines[index].len()).collect();
        let selected = self.selected.min(indices.len() - 1);
        let height = usize::from(body.height);
        self.page.set(height.max(1));
        let start: usize = heights[..selected].iter().sum();
        let within = wrap
            .within(indices[selected])
            .min(heights[selected].saturating_sub(height));
        let focus = start + within..=start + heights[selected] - 1;
        let top = self
            .viewport
            .follow(heights.iter().sum(), height, focus, Keep::Start);
        self.drawn.set((area, top));
        // The first line of each row among the rows' lines.
        let mut row_start = 0;
        for (at, (&index, &row_height)) in indices.iter().zip(&heights).enumerate() {
            if row_start >= top + height {
                break;
            }
            let shown = top.saturating_sub(row_start)..(top + height - row_start).min(row_height);
            let start = row_start;
            row_start += row_height;
            if shown.is_empty() {
                continue;
            }
            let style = self.wrapped_style(index, styles);
            for number in shown {
                let y = start + number - top;
                let line = Rect {
                    y: body.y + u16::try_from(y).unwrap_or(u16::MAX),
                    height: 1,
                    ..body
                };
                let before = match number {
                    0 if self.numbered => {
                        let mark = if at == selected { "› " } else { "  " };
                        format!("{mark}{:>digits$}. ", at + 1, digits = lead - 4)
                    }
                    _ => " ".repeat(lead),
                };
                let spans = std::iter::once(Span::raw(before)).chain(
                    lines[index][number]
                        .spans
                        .iter()
                        .map(|span| span.clone().patch_style(style)),
                );
                frame.render_widget(Line::from_iter(spans), line);
                if at == selected {
                    frame.buffer_mut().set_style(line, styles.selected);
                }
            }
        }
    }

    /// How many lines the rows the filter keeps take in a table `width` columns wide, its heading
    /// included, as a frame of that width wraps them, which the frame then reads again; a table
    /// that does not wrap or shows no rows takes a line a row.
    pub(crate) fn wrapped_lines(&self, width: u16, styles: &Styles) -> usize {
        let (Some(wrap), Shown::Rows(rows)) = (&self.wrap, &self.shown) else {
            return self.rows();
        };
        let lead = self.number_width(self.kept().len());
        let mut cached = wrap.lines.borrow_mut();
        self.wrap_rows(
            &mut cached,
            rows,
            usize::from(width).saturating_sub(lead),
            styles,
        );
        let heading = usize::from(!self.header.is_empty());
        heading
            + self
                .kept()
                .iter()
                .map(|&index| cached.rows[index].len())
                .sum::<usize>()
    }

    /// The style of a wrapped row's text: its tone, the link's underline being on its value's
    /// spans alone.
    fn wrapped_style(&self, index: usize, styles: &Styles) -> Style {
        styles.tone(self.tones.get(index).copied().unwrap_or(Tone::Plain))
    }

    /// Wraps each of `rows` within `width` columns into `cached`, unless it holds them at that
    /// width with the same links: a row's cells two spaces apart, its first padded to the column
    /// its later lines start at, and a link row's last cell in the link's style.
    fn wrap_rows(&self, cached: &mut Lines, rows: &Rows, width: usize, styles: &Styles) {
        if cached.width == width && cached.links == self.links && cached.rows.len() == rows.len() {
            return;
        }
        let under = self
            .wrap
            .as_ref()
            .map_or(0, |wrap| wrap.under)
            .min(width / 2);
        let indent = " ".repeat(under);
        let wrapped = rows
            .iter()
            .enumerate()
            .map(|(index, row)| {
                let last = row.len().saturating_sub(1);
                let spans: Vec<Span<'_>> = row
                    .iter()
                    .enumerate()
                    .map(|(column, text)| {
                        if column == last {
                            return Span::styled(text.as_str(), self.link_style(index, styles));
                        }
                        // The value starts at the column when the label leaves room for it.
                        let used = text::width(text);
                        let gap = if column == 0 && used < under {
                            under - used
                        } else {
                            2
                        };
                        Span::raw(format!("{text}{}", " ".repeat(gap)))
                    })
                    .collect();
                // A value under its column is shown as it is, every space kept.
                let lines = if self.wrap.as_ref().is_some_and(|wrap| wrap.under > 0) {
                    text::wrap_characters(&indent, &spans, width)
                } else {
                    text::wrap_words(Vec::new(), &indent, &spans, width)
                };
                if lines.is_empty() {
                    vec![Line::default()]
                } else {
                    lines
                }
            })
            .collect();
        *cached = Lines {
            width,
            links: self.links.clone(),
            rows: wrapped,
        };
    }
}
