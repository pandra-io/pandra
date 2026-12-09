//! Rows under column headings with a filter: the [`Table`] every list of the console draws with.

#[cfg(test)]
mod tests;
mod wrapped;

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Cell, Paragraph, Row, Table as TableWidget, TableState, Wrap};

use crate::mouse::Click;
use crate::paging::{Paging, paging};
use crate::screen::KeyHint;
use crate::style::{Styles, Tone};
use crate::text::{self, ErrorView};
use crate::widgets::typed::{Edit, Typed};
use crate::widgets::viewport::{Keep, Viewport};

/// The rows a list's load gives: each row's cells, already escaped with
/// [`cell`](crate::text::cell).
pub(crate) type Rows = Vec<Vec<String>>;

/// What a table shows.
#[derive(Debug)]
enum Shown {
    /// Its first load has not arrived.
    Loading,
    /// Its rows.
    Rows(Rows),
    /// The error of its newest load, such as a configuration that cannot be read, in place of
    /// the rows.
    Failed(ErrorView),
}

/// The keys of a table, while its filter is typed and otherwise.
pub(crate) const FILTER_KEYS: [KeyHint; 2] = [
    KeyHint::new(
        "enter",
        "keep the filter",
        "Keep the filter",
        "Keeps the filter and goes back to the list.",
    ),
    KeyHint::new(
        "esc",
        "clear the filter",
        "Clear the filter",
        "Clears the filter and shows every row.",
    ),
];

/// What a table shows when its filter leaves none of its rows.
pub(crate) const NO_MATCHES: &str = "No matches.";

/// Rows under column headings, the selected one kept in sight, and a filter that keeps the rows
/// holding every word typed.
#[derive(Debug)]
pub(crate) struct Table {
    header: &'static [&'static str],
    /// What it shows when there are no rows, such as `No targets.`.
    empty: &'static str,
    shown: Shown,
    /// The selected row, among those the filter keeps.
    selected: usize,
    /// The words a row must hold, as typed.
    filter: Typed,
    /// The indices of the rows the filter keeps, computed when the rows or the filter change.
    kept: Vec<usize>,
    /// Whether the filter is being typed.
    typing: bool,
    /// The rows in sight.
    viewport: Viewport,
    /// The rows of the last frame, a page.
    page: std::cell::Cell<usize>,
    /// The first of the rows drawn across every column, which no column is sized for, such as a
    /// part's users under its fields; none when it is past the last row.
    spanning: usize,
    /// What each row's last cell, its state, says, which its color shows.
    tones: Vec<Tone>,
    /// The tone of each cell of a panel's row before its state, such as a session's last run;
    /// a row or a cell it lacks is plain.
    cell_tones: Vec<Vec<Tone>>,
    /// For each row of a panel, how many columns at the start of its first cell are the item's
    /// name, such as a harness's: what follows it in that cell is dim, and a cut keeps the name and
    /// cuts what follows from its start, so its end, such as a version's last digits, stays; a name
    /// that would leave fewer than `KEPT_END` columns of that end is cut too ([`cut_keeping`]); a
    /// row it lacks is drawn as any other.
    kept_starts: Vec<usize>,
    /// Whether each row is a link, whose last cell, the part Enter opens, is underlined; a row it
    /// lacks is not.
    links: Vec<bool>,
    /// The columns whose cut cells keep their end, such as an agent's name or a reference; every
    /// other column keeps its start.
    ends: Vec<usize>,
    /// Whether it is a panel's list, which shows a failed load as one `error` row and leaves its
    /// lines to the main pane.
    panel: bool,
    /// Whether each row starts with the column that marks the selected one `›` and its number
    /// among the rows shown, as a question's list does.
    numbered: bool,
    /// Where the last frame drew it, and the first of the rows the filter keeps it drew, or the
    /// first of their lines when it wraps.
    drawn: std::cell::Cell<(Rect, usize)>,
    /// What a table whose rows wrap keeps between frames; `None` when its rows are one line each.
    wrap: Option<wrapped::Wrap>,
}

impl Table {
    /// A table with the columns `header`, showing `empty` when it has no rows.
    pub(crate) fn new(header: &'static [&'static str], empty: &'static str) -> Self {
        Self {
            header,
            empty,
            shown: Shown::Loading,
            selected: 0,
            filter: Typed::default(),
            kept: Vec::new(),
            typing: false,
            viewport: Viewport::default(),
            page: std::cell::Cell::new(1),
            spanning: usize::MAX,
            tones: Vec::new(),
            cell_tones: Vec::new(),
            kept_starts: Vec::new(),
            links: Vec::new(),
            ends: Vec::new(),
            panel: false,
            numbered: false,
            drawn: std::cell::Cell::new((Rect::default(), 0)),
            wrap: None,
        }
    }

    /// A panel's list, showing `empty` when it has no rows: each row's item and its state, the
    /// state ending at the area's right edge and the item cut to the columns that row's own state
    /// leaves; a failed load shows as one `error` row, its lines left to the main pane.
    pub(crate) fn panel(empty: &'static str) -> Self {
        Self {
            panel: true,
            ..Self::new(&[], empty)
        }
    }

    /// Starts each row with the column that marks the selected one `›` and its number, as a
    /// pop-up's list is drawn.
    pub(crate) fn numbered(&mut self) {
        self.numbered = true;
    }

    /// The index among all rows of the row shown with `number`, from 1.
    pub(crate) fn numbered_row(&self, number: usize) -> Option<usize> {
        self.kept().get(number.checked_sub(1)?).copied()
    }

    /// The lines of the error its newest load gave in place of the rows.
    pub(crate) fn failure(&self) -> Option<&ErrorView> {
        match &self.shown {
            Shown::Failed(error) => Some(error),
            _ => None,
        }
    }

    /// Shows `rows`, keeping the selection where it was when it still exists.
    pub(crate) fn set_rows(&mut self, rows: Rows) {
        self.set_rows_spanning(rows, usize::MAX);
    }

    /// Shows `rows`, each from the index `spanning` on drawn across every column, two cells in, as
    /// a row under a heading, and cut only at the table's edge, so a long one never narrows or
    /// moves the columns of the others.
    pub(crate) fn set_rows_spanning(&mut self, rows: Rows, spanning: usize) {
        // A load that gives the same rows again, such as a periodic check, keeps a wrapped row's
        // place.
        let same = matches!(&self.shown, Shown::Rows(shown) if *shown == rows);
        self.shown = Shown::Rows(rows);
        self.refilter();
        if !same && let Some(wrap) = &mut self.wrap {
            wrap.forget();
        }
        self.spanning = spanning;
        self.tones.clear();
        self.cell_tones.clear();
        self.kept_starts.clear();
        self.links.clear();
    }

    /// Underlines the last cell of each row whose entry in `links` is `true`: a link's value.
    pub(crate) fn set_links(&mut self, links: Vec<bool>) {
        self.links = links;
    }

    /// The style of the row `index`'s last cell that marks a link.
    fn link_style(&self, index: usize, styles: &Styles) -> Style {
        if self.links.get(index).copied().unwrap_or_default() {
            styles.link
        } else {
            Style::new()
        }
    }

    /// Cuts the cells of `columns` keeping their end, as a path, a reference, or an agent's name
    /// is cut; every other column keeps its start. A panel's columns count from 0 before its
    /// state. Setting the rows leaves them as they are.
    pub(crate) fn keep_ends(&mut self, columns: Vec<usize>) {
        self.ends = columns;
    }

    /// Takes the first `kept_starts[row]` columns of each panel row's first cell as its name: what
    /// follows is dim, and a cut cuts what follows from its start, and the name too where it
    /// would leave fewer than `KEPT_END` columns of what follows ([`cut_keeping`]).
    pub(crate) fn set_kept_starts(&mut self, kept_starts: Vec<usize>) {
        self.kept_starts = kept_starts;
    }

    /// Shows `rows`, each row's last cell, its state, in the color of its tone in `tones`.
    pub(crate) fn set_toned(&mut self, rows: Rows, tones: Vec<Tone>) {
        self.set_rows(rows);
        self.set_tones(tones);
    }

    /// Draws each row's last cell, its state, in the color of its tone in `tones`.
    pub(crate) fn set_tones(&mut self, tones: Vec<Tone>) {
        self.tones = tones;
    }

    /// Shows a panel's `rows`, each cell in the color of its tone in `tones`, its state's
    /// included.
    pub(crate) fn set_cells_toned(&mut self, rows: Rows, mut tones: Vec<Vec<Tone>>) {
        self.set_rows(rows);
        self.tones = tones
            .iter_mut()
            .map(|row| row.pop().unwrap_or(Tone::Plain))
            .collect();
        self.cell_tones = tones;
    }

    /// Shows `lines`, such as an error's, in place of the rows.
    pub(crate) fn set_failed(&mut self, error: ErrorView) {
        self.shown = Shown::Failed(error);
        self.refilter();
    }

    /// Whether it shows an error in place of its rows.
    pub(crate) fn failed(&self) -> bool {
        matches!(self.shown, Shown::Failed(_))
    }

    /// The index among all rows of the selected row, or `None` when no row shows.
    pub(crate) fn selected(&self) -> Option<usize> {
        let kept = self.kept();
        kept.get(self.selected.min(kept.len().checked_sub(1)?))
            .copied()
    }

    /// The value of the selected row, which `y` copies: its last cell, whole, when the row has a
    /// label and a value; `None` for a row of one cell, such as a heading, and for an empty value.
    pub(crate) fn selected_value(&self) -> Option<String> {
        let Shown::Rows(rows) = &self.shown else {
            return None;
        };
        let row = rows.get(self.selected()?)?;
        let value = row.last().filter(|_| row.len() > 1)?.trim_start();
        (!value.is_empty()).then(|| value.to_owned())
    }

    /// Selects the row `index` among all rows, when the filter keeps it.
    pub(crate) fn select(&mut self, index: usize) {
        if let Some(at) = self.kept().iter().position(|&kept| kept == index) {
            self.selected = at;
        }
    }

    /// Whether the filter is being typed.
    pub(crate) fn typing(&self) -> bool {
        self.typing
    }

    /// The filter, while it is typed or kept.
    pub(crate) fn filter(&self) -> Option<&Typed> {
        (self.typing || !self.filter.is_empty()).then_some(&self.filter)
    }

    /// The selected row's place among the rows the filter keeps, from 1, and how many it keeps;
    /// `None` when it keeps none.
    pub(crate) fn position(&self) -> Option<(usize, usize)> {
        let kept = self.kept().len();
        (kept > 0).then(|| (self.selected.min(kept - 1) + 1, kept))
    }

    /// The rows it has before the filter, at least one for the line that says it is loading,
    /// empty, or failed, so that a filter never changes its panel's height.
    pub(crate) fn rows(&self) -> usize {
        match &self.shown {
            Shown::Rows(rows) => rows.len().max(1),
            Shown::Loading | Shown::Failed(_) => 1,
        }
    }

    /// Its keys while its filter is typed; the keys pop-up lists those that move and filter.
    pub(crate) fn keys(&self) -> Vec<KeyHint> {
        if self.typing {
            FILTER_KEYS.to_vec()
        } else {
            Vec::new()
        }
    }

    /// Takes a key that moves the selection or types the filter, or scrolls the lines of a wrapped
    /// row taller than the table; returns whether it took it.
    pub(crate) fn handle(&mut self, key: KeyEvent) -> bool {
        self.scroll_within(key.code) || self.move_or_filter(key)
    }

    fn move_or_filter(&mut self, key: KeyEvent) -> bool {
        if self.typing {
            match key.code {
                KeyCode::Enter => self.typing = false,
                KeyCode::Esc => self.clear_filter(),
                _ => {
                    if self.filter.edit(key) == Edit::Changed {
                        self.refilter();
                        self.selected = 0;
                    }
                }
            }
            return true;
        }
        if let Some(paging) = paging(key) {
            let last = self.kept().len().saturating_sub(1);
            self.selected = match paging {
                Paging::Up(amount) => self.selected.saturating_sub(amount.rows(self.page.get())),
                Paging::Down(amount) => (self.selected + amount.rows(self.page.get())).min(last),
            };
            return true;
        }
        match key.code {
            KeyCode::Char('/') => self.typing = true,
            // Escape clears a kept filter before it goes anywhere else.
            KeyCode::Esc if !self.filter.is_empty() => self.clear_filter(),
            KeyCode::Up | KeyCode::Char('k') => self.selected = self.selected.saturating_sub(1),
            KeyCode::Home => self.selected = 0,
            KeyCode::End => self.selected = self.kept().len().saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                let last = self.kept().len().saturating_sub(1);
                self.selected = (self.selected + 1).min(last);
            }
            _ => return false,
        }
        true
    }

    /// The index among all rows of the row the last frame drew at `row` of the terminal, from the
    /// first row it drew; `None` outside it.
    pub(crate) fn row_at(&self, column: u16, row: u16) -> Option<usize> {
        let (area, top) = self.drawn.get();
        if !area.contains(ratatui::layout::Position::new(column, row)) {
            return None;
        }
        let first = area.y + u16::from(!self.header.is_empty());
        let line = usize::from(row.checked_sub(first)?);
        if self.wrap.is_some() {
            return self.wrapped_row_at(top + line);
        }
        self.kept().get(top + line).copied()
    }

    /// Takes a press at `column` and `row`: selects the row under it, or says it was the selected
    /// one.
    pub(crate) fn click(&mut self, column: u16, row: u16) -> Click {
        match self.row_at(column, row) {
            None => Click::Missed,
            Some(index) if self.selected() == Some(index) => Click::OnSelected,
            Some(index) => {
                self.select(index);
                Click::Selected
            }
        }
    }

    /// Clears the filter, keeping the row it selected selected; with no row selected, the first is.
    fn clear_filter(&mut self) {
        let selected = self.selected();
        self.typing = false;
        self.filter = Typed::default();
        self.refilter();
        self.selected = 0;
        if let Some(index) = selected {
            self.select(index);
        }
    }

    /// Takes pasted text into the filter while it is typed.
    pub(crate) fn paste(&mut self, text: &str) {
        if self.typing && self.filter.paste(text) == Edit::Changed {
            self.refilter();
        }
    }

    /// The indices of the rows the filter keeps.
    fn kept(&self) -> &[usize] {
        &self.kept
    }

    /// Computes the rows the filter keeps: those that hold every word typed, in any letter case.
    fn refilter(&mut self) {
        self.kept = self.filtered();
    }

    fn filtered(&self) -> Vec<usize> {
        let Shown::Rows(rows) = &self.shown else {
            return Vec::new();
        };
        let words: Vec<String> = self
            .filter
            .text()
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        rows.iter()
            .enumerate()
            .filter(|(_, row)| {
                let text = row.join(" ").to_lowercase();
                words.iter().all(|word| text.contains(word.as_str()))
            })
            .map(|(index, _)| index)
            .collect()
    }

    /// Draws it inside `area`; the bottom line shows the filter being typed.
    pub(crate) fn draw(&self, frame: &mut Frame<'_>, area: Rect, styles: &Styles) {
        match &self.shown {
            Shown::Loading => {
                frame.render_widget(Span::styled("Loading...", styles.secondary), area);
            }
            Shown::Failed(_) if self.panel => frame.render_widget(
                Line::from(vec![Span::styled(
                    "error",
                    styles.selected.patch(styles.tone(Tone::Failed)),
                )]),
                area,
            ),
            Shown::Failed(error) => draw_error(frame, area, error, styles),
            // A wrapped table without rows says so as any other.
            Shown::Rows(rows) if self.wrap.is_some() && !self.kept.is_empty() => {
                self.draw_wrapped(frame, area, rows, styles);
            }
            Shown::Rows(rows) => self.draw_rows(frame, area, rows, styles),
        }
    }

    fn draw_rows(&self, frame: &mut Frame<'_>, area: Rect, rows: &Rows, styles: &Styles) {
        let indices = self.kept();
        let kept: Vec<&Vec<String>> = indices.iter().map(|&index| &rows[index]).collect();
        if kept.is_empty() {
            // A filter that leaves no row says so, not that the list is empty.
            let empty = if self.filter.is_empty() {
                self.empty
            } else {
                NO_MATCHES
            };
            frame.render_widget(
                Line::from(cut(empty, usize::from(area.width), Cut::KeepStart)),
                area,
            );
            return;
        }
        let spans = |index: usize| index >= self.spanning;
        // The columns are sized for the rows that do not span them.
        let measured: Vec<usize> = indices
            .iter()
            .copied()
            .filter(|&index| !spans(index))
            .collect();
        // A table without headings, such as an agent's tree, has as many columns as its rows.
        let columns = kept
            .iter()
            .map(|row| row.len())
            .chain([self.header.len()])
            .max()
            .unwrap_or_default();
        // A numbered row's mark and number go before its first cell, within its column.
        let digits = kept.len().to_string().len();
        let lead = if self.numbered { digits + 4 } else { 0 };
        let mut wanted = self.wanted(rows, &measured, columns);
        if let Some(first) = wanted.first_mut() {
            *first += lead;
        }
        let spacing = 2 * columns.saturating_sub(1);
        let room = usize::from(area.width).saturating_sub(spacing);
        let widths = narrowed(&wanted, room);
        let selected = self.selected.min(kept.len() - 1);
        // The cells of the row at `at` among those shown, its first after its mark and number
        // when the table is numbered; the header's at none.
        let cells = |at: Option<usize>, row: &[&str]| -> Vec<String> {
            row.iter()
                .zip(&widths)
                .enumerate()
                .map(|(column, (text, &width))| match at {
                    Some(at) if self.numbered && column == 0 => {
                        let mark = if at == selected { "› " } else { "  " };
                        let text =
                            cut(text, width.saturating_sub(lead), cut_at(&self.ends, column));
                        format!("{mark}{:>digits$}. {text}", at + 1)
                    }
                    _ => cut(text, width, cut_at(&self.ends, column)),
                })
                .collect()
        };
        let constraints = widths
            .iter()
            .map(|&width| Constraint::Length(u16::try_from(width).unwrap_or(u16::MAX)));
        let constraints: Vec<Constraint> = if self.panel {
            vec![Constraint::Length(area.width)]
        } else {
            constraints.collect()
        };
        let columns_of_panel = if self.panel {
            panel_widths(&kept, usize::from(area.width))
        } else {
            Vec::new()
        };
        let drawn = indices.iter().enumerate().map(|(at, &index)| {
            if self.panel {
                let bar = (at == selected).then_some(styles.selected);
                let (cells, state) = self.panel_styles(index, bar, styles);
                let kept = self.kept_starts.get(index).copied().unwrap_or_default();
                return panel_row(
                    &rows[index],
                    (&columns_of_panel, kept, &self.ends),
                    area.width,
                    (&cells, styles.tone(Tone::Dim), state),
                );
            }
            if spans(index) {
                // Drawn over the table below.
                return Row::new(Vec::<String>::new());
            }
            let row: Vec<&str> = rows[index].iter().map(String::as_str).collect();
            self.styled_row(index, cells(Some(at), &row), styles)
        });
        let mut table = TableWidget::new(drawn, constraints)
            .column_spacing(2)
            .row_highlight_style(styles.selected);
        if !self.header.is_empty() {
            table = table.header(Row::new(cells(None, self.header)).style(styles.heading));
        }
        // The selected row stays in sight, and the rows move only when it would leave them.
        let height = usize::from(area.height).saturating_sub(usize::from(!self.header.is_empty()));
        self.page.set(height.max(1));
        let top = self
            .viewport
            .follow(kept.len(), height, selected..=selected, Keep::Start);
        self.drawn.set((area, top));
        let mut state = TableState::default()
            .with_offset(top)
            .with_selected(Some(selected));
        frame.render_stateful_widget(table, area, &mut state);
        self.draw_spanning(frame, area, rows, indices, top..top + height, styles);
    }

    /// The width each of `columns` wants: its widest cell among the rows `measured`, or its
    /// heading.
    fn wanted(&self, rows: &Rows, measured: &[usize], columns: usize) -> Vec<usize> {
        (0..columns)
            .map(|column| {
                measured
                    .iter()
                    .filter_map(|&index| rows[index].get(column))
                    .map(|cell| text::width(cell))
                    .chain(self.header.get(column).map(|heading| text::width(heading)))
                    .max()
                    .unwrap_or_default()
            })
            .collect()
    }

    /// The row `index` of `cells`: its last cell, the state, in its tone and its text underlined
    /// when the row is a link.
    fn styled_row(&self, index: usize, mut cells: Vec<String>, styles: &Styles) -> Row<'static> {
        let last = cells.pop();
        let mut drawn: Vec<Cell<'static>> = cells.into_iter().map(Cell::from).collect();
        if let Some(last) = last {
            // The link's style on the text alone: a cell's style covers its whole column.
            let text = Span::styled(last, self.link_style(index, styles));
            let tone = styles.tone(self.tones.get(index).copied().unwrap_or(Tone::Plain));
            drawn.push(Cell::from(Line::from(text)).style(tone));
        }
        Row::new(drawn)
    }

    /// The styles of the cells of a panel's row `index` before its state, and of its state, for
    /// a row drawn under `bar`, the selected row's style.
    fn panel_styles(
        &self,
        index: usize,
        bar: Option<Style>,
        styles: &Styles,
    ) -> (Vec<Style>, Style) {
        // A blue time would not read on the blue bar of a selected row.
        let barred = bar.is_some_and(|bar| bar.bg.is_some());
        let tone = |tone: Option<&Tone>| match tone.copied().unwrap_or(Tone::Plain) {
            Tone::Time if barred => Style::new(),
            tone => styles.tone(tone),
        };
        let cells = self.cell_tones.get(index).map_or_else(Vec::new, |tones| {
            tones.iter().map(|each| tone(Some(each))).collect()
        });
        (cells, tone(self.tones.get(index)))
    }

    /// Draws the rows from [`spanning`](Self::spanning) on among those of `indices` at `shown`,
    /// across every column, over the table drawn in `area`.
    fn draw_spanning(
        &self,
        frame: &mut Frame<'_>,
        area: Rect,
        rows: &Rows,
        indices: &[usize],
        shown: std::ops::Range<usize>,
        styles: &Styles,
    ) {
        let (top, height) = (shown.start, shown.len());
        let spans = |index: usize| index >= self.spanning;
        let first = area.y + u16::from(!self.header.is_empty());
        for (at, &index) in indices.iter().enumerate().skip(top).take(height) {
            if !spans(index) {
                continue;
            }
            let row = u16::try_from(at - top).unwrap_or(u16::MAX);
            let room = usize::from(area.width).saturating_sub(2);
            // The last cell, such as a long name, is cut first, so the cells before it stay whole;
            // it names a part, so it keeps its end.
            let (lead, last) = match rows[index].split_last() {
                Some((last, lead)) if !lead.is_empty() => {
                    let lead = format!("{}  ", lead.join("  "));
                    let left = room.saturating_sub(text::width(&lead));
                    (
                        cut(&lead, room, Cut::KeepStart),
                        cut(last, left, Cut::KeepEnd),
                    )
                }
                _ => (
                    String::new(),
                    cut(&rows[index].join("  "), room, Cut::KeepEnd),
                ),
            };
            let line = Rect {
                y: first.saturating_add(row),
                height: 1,
                ..area
            };
            frame.render_widget(
                Line::from(vec![
                    Span::raw(format!("  {lead}")),
                    Span::styled(
                        last,
                        self.link_style(index, styles).patch(
                            styles.tone(self.tones.get(index).copied().unwrap_or(Tone::Plain)),
                        ),
                    ),
                ]),
                line,
            );
        }
    }
}

/// The widths of a panel's columns before the state of `rows` on `width` columns: each column as
/// wide as its widest cell, narrowed as a table narrows its columns to leave one column between
/// two and room for the widest state.
fn panel_widths(rows: &[&Vec<String>], width: usize) -> Vec<usize> {
    let items = |row: &&Vec<String>| row.len().saturating_sub(1);
    let columns = rows.iter().map(items).max().unwrap_or_default();
    let wanted: Vec<usize> = (0..columns)
        .map(|column| {
            rows.iter()
                .filter(|row| column < items(row))
                .map(|row| text::width(&row[column]))
                .max()
                .unwrap_or_default()
        })
        .collect();
    let state = rows
        .iter()
        .filter_map(|row| row.last())
        .map(|state| text::width(state))
        .max()
        .unwrap_or_default();
    narrowed(&wanted, width.saturating_sub(columns + state))
}

/// A panel's row on `width` columns: its state ending at the right edge, and its columns before it
/// at `widths`, one column between them, the last that holds text cut to the columns that row's
/// own state leaves; the columns `ends` keep their end when cut, the others their start, and the
/// first `kept` columns of the first cell are a name, cut as [`cut_keeping`] cuts it, followed by
/// what `tail` draws; `styles` are those of the cells before the state, a cell without one plain,
/// of the first cell's tail, and of the state.
fn panel_row(
    row: &[String],
    (widths, kept, ends): (&[usize], usize, &[usize]),
    width: u16,
    styles: (&[Style], Style, Style),
) -> Row<'static> {
    let (cell_styles, tail, state_style) = styles;
    let room = usize::from(width);
    let Some((state, items)) = row.split_last().filter(|(_, items)| !items.is_empty()) else {
        return Row::new(vec![Cell::from(cut(&row.join(" "), room, Cut::KeepStart))]);
    };
    let state_width = text::width(state);
    let room = room.saturating_sub(state_width + 1);
    // Empty cells at the end take no room, so the last text gets what its row leaves.
    let shown = items
        .iter()
        .rposition(|cell| !cell.is_empty())
        .map_or(0, |at| at + 1);
    let mut spans = Vec::new();
    let mut used = 0;
    for (column, cell) in items.iter().take(shown).enumerate() {
        let last = column + 1 == shown;
        let width = if last {
            room.saturating_sub(used)
        } else {
            widths.get(column).copied().unwrap_or_default()
        };
        let at = cut_at(ends, column);
        let style = cell_styles.get(column).copied().unwrap_or_default();
        let drawn = if column == 0 {
            let (name, rest) = cut_keeping(cell, width, kept, at);
            let drawn = text::width(&name) + text::width(&rest);
            spans.push(Span::styled(name, style));
            spans.push(Span::styled(rest, style.patch(tail)));
            drawn
        } else {
            let text = cut(cell, width, at);
            let drawn = text::width(&text);
            spans.push(Span::styled(text, style));
            drawn
        };
        used += drawn;
        if !last {
            let pad = width.saturating_sub(drawn) + 1;
            spans.push(Span::raw(" ".repeat(pad)));
            used += pad;
        }
    }
    let pad = usize::from(width).saturating_sub(used + state_width).max(1);
    spans.push(Span::raw(" ".repeat(pad)));
    spans.push(Span::styled(state.clone(), state_style));
    Row::new(vec![Cell::from(Line::from(spans))])
}

/// The narrowest a column is cut to while another can still give way: enough for `…` and the
/// last segment of a short name.
const NARROWEST: usize = 8;

/// The widths of columns that want `wanted` in `room` columns: each column wider than
/// [`NARROWEST`] gives way alone, the widest first, down to that width, so that short
/// columns, such as an ID, a status, or a time, keep their width while a long name or path is
/// cut; when the table is still too wide, the widest give way together. What rounding leaves
/// goes back to the first columns that were narrowed.
pub(crate) fn narrowed(wanted: &[usize], room: usize) -> Vec<usize> {
    let mut widths = wanted.to_vec();
    let mut widest_first: Vec<usize> = (0..widths.len()).collect();
    widest_first.sort_by_key(|&column| std::cmp::Reverse(wanted[column]));
    for column in widest_first {
        let total: usize = widths.iter().sum();
        if total > room && widths[column] > NARROWEST {
            widths[column] = widths[column].saturating_sub(total - room).max(NARROWEST);
        }
    }
    let every: Vec<usize> = (0..widths.len()).collect();
    let none = vec![0; widths.len()];
    level(&mut widths, &every, &none, room);
    let mut left = room.saturating_sub(widths.iter().sum());
    for (width, &wanted) in widths.iter_mut().zip(wanted) {
        if left > 0 && *width < wanted {
            *width += 1;
            left -= 1;
        }
    }
    widths
}

/// Narrows the widest of `columns` together, each down to the next widest and never below its
/// floor, until `widths` fit `room` or every one of `columns` is at its floor.
fn level(widths: &mut [usize], columns: &[usize], floors: &[usize], room: usize) {
    loop {
        let total: usize = widths.iter().sum();
        let open: Vec<usize> = columns
            .iter()
            .copied()
            .filter(|&column| widths[column] > floors[column])
            .collect();
        let Some(widest) = open.iter().map(|&column| widths[column]).max() else {
            return;
        };
        if total <= room {
            return;
        }
        let at: Vec<usize> = open
            .iter()
            .copied()
            .filter(|&column| widths[column] == widest)
            .collect();
        let next = columns
            .iter()
            .map(|&column| widths[column])
            .filter(|&width| width < widest)
            .max()
            .unwrap_or_default();
        let lower = widest
            .saturating_sub((total - room).div_ceil(at.len()))
            .max(next);
        for column in at {
            widths[column] = lower.max(floors[column]);
        }
    }
}

/// Which end of a text a cut keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cut {
    /// Its start, as a message or a description is cut.
    KeepStart,
    /// Its end, where the name is, as a path, a reference, or an agent's name is cut.
    KeepEnd,
}

/// How a cell of `column` is cut, where the columns `ends` keep their end.
fn cut_at(ends: &[usize], column: usize) -> Cut {
    if ends.contains(&column) {
        Cut::KeepEnd
    } else {
        Cut::KeepStart
    }
}

/// `text` cut to `width` columns, with `…` in place of what is left out, keeping the end `at`
/// says whatever characters the text holds. Kept at its end, the local project's `. (DIR)` is cut
/// inside its parentheses, so that the `. (` that marks it stays. The cut falls between the
/// graphemes ratatui draws.
pub(crate) fn cut(text: &str, width: usize, at: Cut) -> String {
    let local = text
        .strip_prefix(LOCAL.0)
        .and_then(|rest| rest.strip_suffix(LOCAL.1));
    if text::width(text) <= width {
        text.to_owned()
    } else if width == 0 {
        String::new()
    } else if at == Cut::KeepEnd
        && let Some(directory) = local
        && let Some(room) = width.checked_sub(text::width(LOCAL.0) + text::width(LOCAL.1) + 1)
    {
        format!(
            "{}…{}{}",
            LOCAL.0,
            text::end_within(directory, room),
            LOCAL.1
        )
    } else if at == Cut::KeepEnd {
        format!("…{}", text::end_within(text, width - 1))
    } else {
        format!("{}…", text::start_within(text, width - 1))
    }
}

/// The columns of the end of what follows a name that a cut keeps, cutting the name when it must:
/// enough for the last digits of a version, or the end of a platform's name or a source.
const KEPT_END: usize = 4;

/// `text`, whose first `kept` columns are a name, cut to `width` columns, as the name and what
/// follows it. A cut keeps the name and the end of what follows, with `…` in place of the start
/// of what follows, as a harness's name and the last digits of its version; when the name leaves
/// fewer than [`KEPT_END`] columns of that end, the name is cut too, keeping its start and the
/// default's mark ` *` after it. Without a name, or with nothing after it, the text is cut as
/// [`cut`] cuts it at `at`.
fn cut_keeping(text: &str, width: usize, kept: usize, at: Cut) -> (String, String) {
    if kept == 0 {
        return (cut(text, width, at), String::new());
    }
    let name = text::start_within(text, kept);
    let rest = &text[name.len()..];
    if text::width(text) <= width {
        return (name, rest.to_owned());
    }
    if rest.is_empty() || width < 2 {
        return (cut(text, width, at), String::new());
    }
    let end = width
        .saturating_sub(text::width(&name) + 1)
        .max(KEPT_END.min(text::width(rest)).min(width - 2));
    let room = width - 1 - end;
    let start = match name.strip_suffix(" * ") {
        Some(stem) if text::width(&name) > room && room > 3 => {
            format!("{} * ", text::start_within(stem, room - 3))
        }
        _ => text::start_within(&name, room),
    };
    (start, format!("…{}", text::end_within(rest, end)))
}

/// What the local project's name starts and ends with, around its directory.
pub(crate) const LOCAL: (&str, &str) = (". (", ")");

/// Draws `error` inside `area`, as the error pop-up lays it out ([`ErrorView::rows`]).
pub(crate) fn draw_error(frame: &mut Frame<'_>, area: Rect, error: &ErrorView, styles: &Styles) {
    draw_error_from(frame, area, error, styles, 0);
}

/// [`draw_error`] scrolled down `scroll` rows.
pub(crate) fn draw_error_from(
    frame: &mut Frame<'_>,
    area: Rect,
    error: &ErrorView,
    styles: &Styles,
    scroll: u16,
) {
    let rows = Paragraph::new(error.rows(area.width, styles)).scroll((scroll, 0));
    frame.render_widget(rows, area);
}

/// How many rows a paragraph of `lines` takes at `width` columns once it wraps.
pub(crate) fn paragraph_height(lines: Vec<Line<'_>>, width: u16) -> usize {
    Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .line_count(width)
}

/// How many rows `error` takes at `width` columns, as [`draw_error`] lays it out.
pub(crate) fn error_height(error: &ErrorView, width: u16, styles: &Styles) -> usize {
    error.rows(width, styles).len()
}

/// How many rows [`with_lines_above`] gives `above` at `width` columns, the line under it
/// included.
pub(crate) fn lines_above_height(above: Option<&ErrorView>, width: u16, styles: &Styles) -> usize {
    above.map_or(0, |above| error_height(above, width, styles) + 1)
}

/// Draws `above` over what `body` draws in the rest of `area`: an error, a warning, or a line that
/// says how something ended, laid out as the error pop-up lays it out; nothing when there is none.
pub(crate) fn with_lines_above(
    frame: &mut Frame<'_>,
    area: Rect,
    above: Option<&ErrorView>,
    styles: &Styles,
    body: impl FnOnce(&mut Frame<'_>, Rect),
) {
    let height = u16::try_from(lines_above_height(above, area.width, styles)).unwrap_or(u16::MAX);
    let [top, rest] =
        Layout::vertical([Constraint::Length(height), Constraint::Fill(1)]).areas(area);
    if let Some(above) = above {
        draw_error(frame, top, above, styles);
    }
    body(frame, rest);
}

/// What the bottom line says of a listing's `warnings`, which `w` shows; none without one.
pub(crate) fn warnings_line(warnings: &[ErrorView]) -> Option<String> {
    match warnings.len() {
        0 => None,
        1 => Some("1 warning: w shows it".to_owned()),
        count => Some(format!("{count} warnings: w shows them")),
    }
}

/// The screen `w` opens: every one of `warnings`.
pub(crate) fn warnings_screen(warnings: &[ErrorView]) -> Option<Box<dyn crate::screen::Screen>> {
    if warnings.is_empty() {
        return None;
    }
    Some(Box::new(crate::screens::message::NoticeScreen::of(
        "Notice",
        warnings.to_vec(),
    )))
}

/// A panel's warnings from the listings it reads, such as a record `agent list` left out, which
/// the bottom line says once when they change and `w` shows whole.
#[derive(Debug, Default)]
pub(crate) struct Warnings {
    shown: Vec<ErrorView>,
    said: Option<ErrorView>,
}

impl Warnings {
    /// Keeps `warnings`, said in the bottom line when they differ from the last load's, so a
    /// panel without the focus keeps its rows in sight.
    pub(crate) fn set(&mut self, warnings: Vec<ErrorView>) {
        if warnings != self.shown {
            self.said = warnings_line(&warnings).map(|line| ErrorView::notice(&line));
        }
        self.shown = warnings;
    }

    /// The hint of `w`, when there is a warning to show.
    pub(crate) fn key(&self) -> Option<KeyHint> {
        self.key_with(
            "Shows what the listings this panel reads warned about, with the steps that fix it.",
        )
    }

    /// The hint of `w` with a caller-specific explanation, when there is a warning to show.
    pub(crate) fn key_with(&self, explanation: &'static str) -> Option<KeyHint> {
        (!self.shown.is_empty()).then(|| {
            KeyHint::new(
                "w",
                "show the warnings",
                "Show the listing's warnings",
                explanation,
            )
        })
    }

    /// The screen `key` opens: the warnings for `w`, when there is one.
    pub(crate) fn opened(&self, key: KeyEvent) -> Option<Box<dyn crate::screen::Screen>> {
        if key.code == KeyCode::Char('w') {
            warnings_screen(&self.shown)
        } else {
            None
        }
    }

    /// What the bottom line says of the last change; taken once.
    pub(crate) fn said(&mut self) -> Option<ErrorView> {
        self.said.take()
    }
}
