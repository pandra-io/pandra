//! What frames the screens: each panel's border with its number and its place, the main pane's
//! border with its tabs, a pop-up's border and title in the middle, the bottom line with the
//! keys, and the message of a terminal too small for the console.
//!
//! The bottom line follows Codex's TUI (`codex-rs/tui/src/footer_hint.rs`): each key in bold, its
//! label after it, the hints apart by ` · `.

use std::cell::Cell;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::symbols::border;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Padding, Paragraph, Wrap};
use unicode_segmentation::UnicodeSegmentation;

use crate::app::CONSOLE_KEYS;
use crate::layout::{self, ScreenMode};
use crate::screen::KeyHint;
use crate::style::Styles;
use crate::text::Naming;
use crate::widgets::typed::Typed;

#[cfg(test)]
mod tests;

/// The smallest terminal the console draws on.
const MIN_SIZE: (u16, u16) = (60, 15);

/// What a terminal smaller than [`MIN_SIZE`] shows instead of the console.
const TOO_SMALL: &str = "The console needs at least 60 by 15 characters";

/// Whether a frame of `area` is large enough to show the console.
pub(crate) fn fits(area: Rect) -> bool {
    area.width >= MIN_SIZE.0 && area.height >= MIN_SIZE.1
}

/// Draws the message of a terminal too small for the console.
pub(crate) fn too_small(frame: &mut Frame<'_>) {
    let message = Paragraph::new(TOO_SMALL).wrap(Wrap { trim: true });
    frame.render_widget(message, frame.area());
}

/// Whether a border marks what has the focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Border {
    /// Heavy lines, which mark the focus with color or without.
    Focused,
    Plain,
}

impl Border {
    fn kind(self) -> BorderType {
        match self {
            Border::Focused => BorderType::Thick,
            Border::Plain => BorderType::Plain,
        }
    }

    fn style(self, styles: &Styles) -> Style {
        match self {
            Border::Focused => styles.focused,
            Border::Plain => Style::new(),
        }
    }
}

/// A title's tabs: their names and the index of the one shown, which is marked.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Tabs<'a> {
    pub(crate) names: &'a [&'a str],
    /// `None` for a panel of one section, whose name is a title rather than a tab.
    pub(crate) current: Option<usize>,
}

/// The title of the border of `area`: `lead` in the border's style, then the names of `tabs` apart
/// by ` - `, the current one in the current tab's color and the others and the ` - ` in the
/// terminal's own, as gocui's `drawTitle` colors only the current tab; returns it and the columns
/// of each tab between the corners. A title without a current tab, a panel's of one section, is in
/// the border's style and has no tab to press.
fn tab_title(
    area: Rect,
    lead: &str,
    tabs: Tabs<'_>,
    border: Border,
    styles: &Styles,
) -> (Line<'static>, Vec<std::ops::Range<u16>>) {
    let style = border.style(styles);
    // A reset, since a title's cells take the border's style first.
    let tab_style = if tabs.current.is_some() {
        Style::reset()
    } else {
        style
    };
    let mut spans = Vec::new();
    let mut columns = Vec::new();
    // The title starts after the corner and is cut before the other.
    let mut at = area.x.saturating_add(1);
    let end = area.right().saturating_sub(1);
    if !lead.is_empty() {
        spans.push(Span::styled(lead.to_owned(), style));
        at = at.saturating_add(u16::try_from(crate::text::width(lead)).unwrap_or(u16::MAX));
    }
    for (index, name) in tabs.names.iter().enumerate() {
        if index > 0 {
            spans.push(Span::styled(" - ", tab_style));
            at = at.saturating_add(3);
        }
        let width = u16::try_from(crate::text::width(name)).unwrap_or(u16::MAX);
        if tabs.current.is_some() {
            columns.push(at.min(end)..at.saturating_add(width).min(end));
        }
        at = at.saturating_add(width);
        spans.push(if tabs.current == Some(index) {
            let current = match border {
                Border::Focused => styles.current.add_modifier(Modifier::BOLD),
                Border::Plain => styles.current,
            };
            Span::styled((*name).to_owned(), current)
        } else {
            Span::styled((*name).to_owned(), tab_style)
        });
    }
    (Line::from(spans), columns)
}

/// Draws a panel's border in `area`, titled with its `number` and `tabs`, and naming `position`,
/// the selected row's place, at the right of its bottom border; returns the area inside it and the
/// columns of each tab in the title's row. A panel of one row is its title's row alone.
pub(crate) fn panel(
    frame: &mut Frame<'_>,
    area: Rect,
    number: usize,
    tabs: Tabs<'_>,
    position: Option<(usize, usize)>,
    border: Border,
    styles: &Styles,
) -> (Rect, Vec<std::ops::Range<u16>>) {
    let style = border.style(styles);
    let (title, columns) = tab_title(area, &format!("[{number}] "), tabs, border, styles);
    let mut block = Block::bordered()
        .border_type(border.kind())
        .border_style(style)
        .title(title);
    if area.height < 3 {
        block = block.borders(Borders::TOP | Borders::LEFT | Borders::RIGHT);
    } else if let Some((at, of)) = position {
        // One column of the border after it, as the spec's example shows.
        let line = match border {
            Border::Focused => border::THICK.horizontal_bottom,
            Border::Plain => border::PLAIN.horizontal_bottom,
        };
        block = block.title_bottom(
            Line::from(vec![
                Span::styled(format!("{at} of {of}"), style),
                Span::styled(line, style),
            ])
            .right_aligned(),
        );
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);
    (inner, columns)
}

/// Draws the main pane's border in `area`, titled with `tabs`, the current one marked; returns the
/// area inside it and the columns of each tab in the title's row.
pub(crate) fn main(
    frame: &mut Frame<'_>,
    area: Rect,
    tabs: Tabs<'_>,
    border: Border,
    styles: &Styles,
) -> (Rect, Vec<std::ops::Range<u16>>) {
    let (title, columns) = tab_title(area, "", tabs, border, styles);
    let block = Block::bordered()
        .border_type(border.kind())
        .border_style(border.style(styles))
        .title(title);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    (inner, columns)
}

/// Where the pop-up of a sequence of questions stands, so that it neither moves nor gets shorter
/// from one question to the next: the frame's area it was placed in, and its own.
#[derive(Debug, Default)]
pub(crate) struct Placement(Cell<Option<(Rect, Rect)>>);

impl Placement {
    /// The area of a pop-up that wants `wanted` in `screen` and `height` rows with its border:
    /// the last one placed in the same screen, or `wanted` in another screen, as after a resize,
    /// its top row kept, grown down to `height` and never shorter, at most to the row above the
    /// screen's last row.
    fn place(&self, screen: Rect, wanted: Rect, height: usize) -> Rect {
        let held = match self.0.get() {
            Some((placed_in, held)) if placed_in == screen => held,
            _ => wanted,
        };
        let room = screen.bottom().saturating_sub(held.y + 1);
        let area = Rect {
            height: u16::try_from(height)
                .unwrap_or(u16::MAX)
                .min(room)
                .max(held.height),
            ..held
        };
        self.0.set(Some((screen, area)));
        area
    }

    /// Forgets the place, as a sequence ends.
    pub(crate) fn release(&self) {
        self.0.set(None);
    }
}

/// Draws a pop-up titled `title` in the middle of the frame, as tall as the lines `height` gives
/// for the width inside its border and at most three quarters of the rows, or where `placement`
/// keeps it, grown down to the row above the bottom line, and its content through `body`; returns
/// its area and the area inside its border.
pub(crate) fn popup(
    frame: &mut Frame<'_>,
    title: &Naming,
    height: impl FnOnce(u16) -> usize,
    placement: Option<&Placement>,
    styles: &Styles,
    body: impl FnOnce(&mut Frame<'_>, Rect),
) -> (Rect, Rect) {
    let area = frame.area();
    let width = layout::popup(area, 0).width;
    // A title wider than the border between the corners cuts the part's name it holds first, a
    // path or a reference keeping its end, so that its words stay.
    let title = title.cut(usize::from(width.saturating_sub(2)), 1);
    let block = Block::bordered()
        .border_type(Border::Focused.kind())
        .border_style(styles.focused)
        .padding(Padding::horizontal(1))
        .title(Span::styled(title, styles.focused));
    let inner_width = block.inner(Rect::new(0, 0, width, 3)).width;
    let lines = height(inner_width);
    let wanted = layout::popup(area, lines);
    // A sequence's pop-up grows past three quarters of the rows, down to the bottom line.
    let area = placement.map_or(wanted, |placement| {
        placement.place(area, wanted, lines.saturating_add(2))
    });
    frame.render_widget(Clear, area);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    body(frame, inner);
    (area, inner)
}

/// Draws a rule across a pop-up at row `y`, joined to its border: `inner` is the area inside the
/// border and its column of padding, as [`popup`] gives it. Without color the line itself marks
/// the split.
pub(crate) fn rule(frame: &mut Frame<'_>, inner: Rect, y: u16, styles: &Styles) {
    let buffer = frame.buffer_mut();
    let left = inner.x.saturating_sub(2);
    let right = inner.right() + 1;
    for x in left..=right {
        let symbol = if x == left {
            "┠"
        } else if x == right {
            "┨"
        } else {
            "─"
        };
        if let Some(cell) = buffer.cell_mut((x, y)) {
            cell.set_symbol(symbol).set_style(styles.focused);
        }
    }
}

/// Draws `question`'s rows at the bottom of `area`, the area inside a pop-up's border and
/// padding, under a rule, and returns the area left above the rule; on an area too short for
/// them and the rule, draws nothing and leaves no area.
pub(crate) fn question_below(
    frame: &mut Frame<'_>,
    area: Rect,
    question: Vec<Line<'static>>,
    styles: &Styles,
) -> Rect {
    let rows = u16::try_from(question.len()).unwrap_or(u16::MAX);
    if area.height <= rows {
        return Rect { height: 0, ..area };
    }
    let top = area.bottom() - rows;
    rule(frame, area, top - 1, styles);
    frame.render_widget(
        Paragraph::new(question),
        Rect::new(area.x, top, area.width, rows),
    );
    Rect {
        height: area.height - rows - 1,
        ..area
    }
}

/// The bottom line's parts.
pub(crate) struct Bottom<'a> {
    /// What a running change is doing, or what one said.
    pub(crate) notice: Option<&'a Naming>,
    /// The filter being typed, with its cursor, which takes the line.
    pub(crate) filter: Option<&'a Typed>,
    /// The focused panel's filter, kept with Enter, which starts the line while it stays.
    pub(crate) kept: Option<&'a str>,
    /// The keys of what has the focus.
    pub(crate) keys: &'a [KeyHint],
    /// Whether the console's own keys act, as they do outside a pop-up and a filter being typed.
    pub(crate) console: bool,
    /// Where Escape goes back to, from the main pane or to a jump.
    pub(crate) back: Back<'a>,
    /// Where ← goes up to from the main pane, a panel's name, when that is not where Escape goes.
    pub(crate) up: Option<&'a str>,
    /// The screen mode, which decides the zoom hint: whether `+` zooms in and `_` zooms out.
    pub(crate) mode: ScreenMode,
}

/// Where Escape goes back to, which the bottom line names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Back<'a> {
    /// Nowhere: the focus is on a panel and no jump is kept.
    No,
    /// From the main pane to its panel, of this name.
    ToPanel(&'a str),
    /// To the row of the latest jump, which came from the item of this title, escaped.
    To(&'a str),
}

/// The fewest columns the name in `back to NAME` is cut to before the bottom line leaves out a
/// key.
const BACK_NAME: usize = 20;

/// The words of the console's `esc` before where it goes back to.
const BACK_TO: &str = "back to ";

/// The words before a filter typed in the bottom line.
const FILTER: &str = "filter: ";

/// Draws the bottom line in `area`.
pub(crate) fn bottom(frame: &mut Frame<'_>, area: Rect, bottom: &Bottom<'_>, styles: &Styles) {
    if let Some(filter) = bottom.filter {
        typed_filter(frame, area, filter, styles);
        return;
    }
    let mut hints: Vec<Hint> = Vec::new();
    // The console's `esc` names where it goes, unless the screen lists an `esc` of its own.
    let own_escape = bottom.keys.iter().any(|hint| hint.key == "esc");
    let named = match bottom.back {
        Back::To(name) | Back::ToPanel(name) if bottom.console && !own_escape => {
            Some(Naming::new(BACK_TO, name, ""))
        }
        _ => None,
    };
    if let Some(named) = &named {
        if let Some(up) = bottom.up {
            hints.push(Hint::new(Kind::Up, "←", up));
        }
        hints.push(Hint::new(Kind::Back, "esc", named.as_str()));
    }
    hints.extend(bottom.keys.iter().map(|hint| {
        // A key the console also has, such as a pop-up's `esc`, stays as the console's do.
        let kind =
            if hint.key == "esc" || CONSOLE_KEYS.iter().any(|console| console.key == hint.key) {
                Kind::Console
            } else {
                Kind::Screen
            };
        Hint::new(kind, hint.key, hint.label)
    }));
    if bottom.console {
        hints.push(Hint::new(Kind::Next, "tab", "next panel"));
        // The keys that change the screen mode now, as one hint.
        hints.push(match bottom.mode {
            ScreenMode::Normal => Hint::new(Kind::ZoomIn, "+", "zoom in"),
            ScreenMode::Half => Hint::new(Kind::ZoomOut, "+/_", "zoom in/out"),
            ScreenMode::Full => Hint::new(Kind::ZoomOut, "_", "zoom out"),
        });
        // A key the screen lists itself is listed once.
        hints.extend(
            CONSOLE_KEYS
                .iter()
                .filter(|hint| !bottom.keys.iter().any(|own| own.key == hint.key))
                .map(|hint| Hint::new(Kind::Console, hint.key, hint.label)),
        );
    }
    let mut spans = Vec::new();
    let mut room = usize::from(area.width);
    // What a change said starts the line until the next key, before a kept filter.
    if let Some(notice) = bottom.notice {
        let notice = notice.cut(room, 1);
        room = room.saturating_sub(crate::text::width(&notice) + 2);
        spans.push(Span::raw(notice));
        spans.push(Span::raw("  "));
    }
    // As lazygit keeps `Filter: matches for 'x'` on its status line.
    if let Some(kept) = bottom.kept {
        let lead = Line::from(vec![
            Span::styled(FILTER, styles.key),
            Span::raw(kept.to_owned()),
            Span::styled(" · ", styles.secondary),
            Span::styled("esc", styles.key),
            Span::styled(" clear", styles.secondary),
        ]);
        room = room.saturating_sub(lead.width() + 2);
        spans.extend(lead.spans);
        spans.push(Span::raw("  "));
    }
    // The name in `back to NAME` is cut down to 20 columns before a hint is left out, and further
    // only once the hints left are the way back and the console's own.
    cut_back(&mut hints, named.as_ref(), room, BACK_NAME);
    fit(&mut hints, room);
    cut_back(&mut hints, named.as_ref(), room, 1);
    spans.extend(line(&hints, styles).spans);
    frame.render_widget(Line::from(spans), area);
}

/// Draws `filter` being typed in the line `area` with the terminal's cursor on it: `filter: `,
/// then its words, those before the cursor cut at their start with `…` when they and the cells of
/// the character under the cursor do not fit, so that the cursor and that character stay on the
/// line.
fn typed_filter(frame: &mut Frame<'_>, area: Rect, filter: &Typed, styles: &Styles) {
    let width = usize::from(area.width);
    let (before, after) = filter.text().split_at(filter.before().len());
    let lead = crate::text::width(FILTER);
    // The cursor's cell, or both cells of a wide character under it.
    let under = after
        .graphemes(true)
        .next()
        .map_or(1, |grapheme| crate::text::width(grapheme).max(1));
    let before = if lead + crate::text::width(before) + under > width {
        format!(
            "…{}",
            crate::text::end_within(before, width.saturating_sub(lead + 1 + under))
        )
    } else {
        before.to_owned()
    };
    let column = lead + crate::text::width(&before);
    let line = Line::from(vec![
        Span::styled(FILTER, styles.key),
        Span::raw(before),
        Span::raw(after.to_owned()),
    ]);
    frame.render_widget(line, area);
    if let Ok(column) = u16::try_from(column)
        && column < area.width
    {
        frame.set_cursor_position((area.x + column, area.y));
    }
}

/// What a hint of the bottom line is, which decides when it is left out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// `← NAME`, where ← goes up to.
    Up,
    /// `esc back to NAME`.
    Back,
    /// A key of what has the focus.
    Screen,
    /// `tab next panel`.
    Next,
    /// `+ zoom in`, the normal mode's zoom hint.
    ZoomIn,
    /// A zoom hint that holds `_`, the way back to a smaller mode: `+/_ zoom in/out` or
    /// `_ zoom out`.
    ZoomOut,
    /// `? keys` and `q quit`, which always stay.
    Console,
}

/// A hint of the bottom line: a key and its label.
#[derive(Debug, Clone)]
struct Hint {
    kind: Kind,
    key: &'static str,
    label: String,
}

impl Hint {
    fn new(kind: Kind, key: &'static str, label: &str) -> Self {
        Self {
            kind,
            key,
            label: label.to_owned(),
        }
    }
}

/// Cuts the name in `esc back to NAME` until `hints` fit `width`, down to `least` columns.
fn cut_back(hints: &mut [Hint], named: Option<&Naming>, width: usize, least: usize) {
    let excess = hints_width(hints).saturating_sub(width);
    let (Some(named), Some(back)) = (named, hints.iter_mut().find(|hint| hint.kind == Kind::Back))
    else {
        return;
    };
    if excess == 0 {
        return;
    }
    // Only the name is cut, never the words before it, until the floor is 1.
    let floor = if least == 1 {
        0
    } else {
        crate::text::width(BACK_TO) + least
    };
    let columns = crate::text::width(&back.label)
        .saturating_sub(excess)
        .max(floor);
    back.label = named.cut(columns, least);
}

/// Leaves out whole hints until `hints` fit `width`: `+ zoom in`, then `tab next panel`, then a
/// zoom hint that holds `_`, then `← NAME`, then the screen's own from the last, as Codex's footer
/// drops its parts; the way back and the console's own, `?` among them, which lists every key,
/// stay. A zoom hint that holds `_` stays longer than Tab, since it is the way back from a zoomed
/// mode.
fn fit(hints: &mut Vec<Hint>, width: usize) {
    while hints_width(hints) > width
        && let Some(index) = hints
            .iter()
            .position(|hint| hint.kind == Kind::ZoomIn)
            .or_else(|| hints.iter().position(|hint| hint.kind == Kind::Next))
            .or_else(|| hints.iter().position(|hint| hint.kind == Kind::ZoomOut))
            .or_else(|| hints.iter().position(|hint| hint.kind == Kind::Up))
            .or_else(|| hints.iter().rposition(|hint| hint.kind == Kind::Screen))
    {
        hints.remove(index);
    }
}

/// The columns `hints` take on the bottom line.
fn hints_width(hints: &[Hint]) -> usize {
    let apart = hints.len().saturating_sub(1) * 3;
    hints
        .iter()
        .map(|hint| crate::text::width(hint.key) + 1 + crate::text::width(&hint.label))
        .sum::<usize>()
        + apart
}

/// `hints` as the bottom line shows them.
fn line(hints: &[Hint], styles: &Styles) -> Line<'static> {
    let mut spans = Vec::new();
    for (index, hint) in hints.iter().enumerate() {
        if index > 0 {
            spans.push(Span::styled(" · ", styles.secondary));
        }
        spans.push(Span::styled(hint.key, styles.key));
        spans.push(Span::styled(format!(" {}", hint.label), styles.secondary));
    }
    Line::from(spans)
}
