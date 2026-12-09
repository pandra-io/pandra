//! Where the panels, the main pane, the bottom line, and a pop-up go on the terminal, as
//! lazydocker arranges its screen (`pkg/gui/arrangement.go`) and lazygit sizes its pop-ups
//! (`getPopupPanelDimensionsAux` in `pkg/gui/controllers/helpers/confirmation_helper.go`).

#[cfg(test)]
mod tests;

use ratatui::layout::{Constraint, Layout, Rect};

use crate::panes::Focus;
use crate::sections::{Panel, Section};

/// The fewest rows of the panels' column for every panel to keep one row inside its border;
/// below, each panel without the focus keeps only its title's row.
const PANEL_SQUASH_ROWS: u16 = 18;

/// The rows of the Settings panel, its one row and its border, which take no part in how the
/// other panels share the column.
const SETTINGS_ROWS: u16 = 3;

/// The widest a terminal is, and the fewest rows it has, for the panels to stack above the main
/// pane, as lazydocker's portrait mode (`width <= 84 && height > 45`).
const PORTRAIT_WIDTH: u16 = 84;
const PORTRAIT_HEIGHT: u16 = 46;

/// A pop-up's width, the width the command line's summaries are written for.
const POPUP_WIDTH: u16 = 80;

/// Where each part of the console goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Arrangement {
    /// The panels, in [`Panel::ALL`]'s order.
    pub(crate) panels: [Rect; 6],
    pub(crate) main: Rect,
    /// The last row.
    pub(crate) bottom: Rect,
}

/// What the arrangement depends on besides the terminal's size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct View {
    /// The section whose panel has the focus, or had it last while the main pane or a pop-up has
    /// it.
    pub(crate) followed: Section,
    /// Whether the main pane has the focus.
    pub(crate) main_focused: bool,
    /// The rows each panel's longest tab has before its filter, in [`Panel::ALL`]'s order.
    pub(crate) rows: [usize; 6],
    pub(crate) mode: ScreenMode,
}

/// How much of the terminal what has the focus takes, as lazygit's and lazydocker's screen modes;
/// a larger mode is later in the order, and so is a richer set of a panel's columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ScreenMode {
    /// The panels down the left and the main pane beside them.
    Normal,
    /// What has the focus beside the other, each half the width; the main pane with the focus
    /// alone.
    Half,
    /// What has the focus alone.
    Full,
}

impl ScreenMode {
    /// The larger mode, as `+` changes it with `focus`: full stays full, and while the main pane
    /// has the focus, half stays half too, since the main pane shows the same in both.
    pub(crate) fn next(self, focus: Focus) -> ScreenMode {
        match (self, focus) {
            (ScreenMode::Normal, _) | (ScreenMode::Half, Focus::Main) => ScreenMode::Half,
            (ScreenMode::Half | ScreenMode::Full, _) => ScreenMode::Full,
        }
    }

    /// The smaller mode, as `_` changes it with `focus`: normal stays normal, and while the main
    /// pane has the focus, full goes back to normal, as half does.
    pub(crate) fn previous(self, focus: Focus) -> ScreenMode {
        match (self, focus) {
            (ScreenMode::Full, Focus::Panel(_)) => ScreenMode::Half,
            _ => ScreenMode::Normal,
        }
    }
}

/// Which of `+` and `_` change the screen mode, which the bottom line's zoom hint names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Zoom {
    /// Only `+`.
    In,
    /// Both.
    InOut,
    /// Only `_`.
    Out,
}

/// Which of `+` and `_` change `mode` while `focus` has the focus.
pub(crate) fn zoom(mode: ScreenMode, focus: Focus) -> Zoom {
    match (mode.next(focus) != mode, mode.previous(focus) != mode) {
        (true, true) => Zoom::InOut,
        (false, _) => Zoom::Out,
        (true, false) => Zoom::In,
    }
}

/// The fewest columns inside a panel's border for the full mode's set of columns, and for the
/// half mode's.
const FULL_COLUMNS: u16 = 78;
const HALF_COLUMNS: u16 = 58;

/// The set of columns a panel with `inner_width` columns inside its border shows in `mode`: the
/// richest set that fits it, and never less than `mode`'s own.
pub(crate) fn columns(mode: ScreenMode, inner_width: u16) -> ScreenMode {
    let fits = if inner_width >= FULL_COLUMNS {
        ScreenMode::Full
    } else if inner_width >= HALF_COLUMNS {
        ScreenMode::Half
    } else {
        ScreenMode::Normal
    };
    fits.max(mode)
}

/// The arrangement of `area` for `view`: in the normal mode, each panel as tall as its rows and
/// its border, as lazygit's `gui.shrinkSidePanelsToContent` sizes its panels; in the half and
/// full modes, what has the focus larger and the panels without it hidden, each a zero `Rect`.
pub(crate) fn arrange(area: Rect, view: &View) -> Arrangement {
    let [above, bottom] =
        Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(area);
    let stacked = area.width <= PORTRAIT_WIDTH && area.height >= PORTRAIT_HEIGHT;
    let (panel, main) = match view.mode {
        ScreenMode::Normal => {
            let (column, main) = if stacked {
                let [column, main] =
                    Layout::vertical([Constraint::Length(above.height / 3), Constraint::Fill(1)])
                        .areas(above);
                (column, main)
            } else {
                let [column, main] =
                    Layout::horizontal([Constraint::Length(above.width / 3), Constraint::Fill(1)])
                        .areas(above);
                (column, main)
            };
            return Arrangement {
                panels: normal_panels(column, view),
                main,
                bottom,
            };
        }
        // The main pane with the focus alone, in either zoomed mode and either layout.
        ScreenMode::Half | ScreenMode::Full if view.main_focused => (Rect::default(), above),
        ScreenMode::Full => (above, Rect::default()),
        ScreenMode::Half if stacked => {
            let [top, rest] =
                Layout::vertical([Constraint::Length(above.height / 2), Constraint::Fill(1)])
                    .areas(above);
            (top, rest)
        }
        ScreenMode::Half => {
            let [left, right] =
                Layout::horizontal([Constraint::Length(above.width / 2), Constraint::Fill(1)])
                    .areas(above);
            (left, right)
        }
    };
    let mut panels = [Rect::default(); 6];
    panels[Panel::of(view.followed).index()] = panel;
    Arrangement {
        panels,
        main,
        bottom,
    }
}

/// The normal mode's panels in `column`: the Settings panel's three rows at its top, and the
/// others sharing the rest.
fn normal_panels(column: Rect, view: &View) -> [Rect; 6] {
    // The column's rows decide, not the terminal's, as lazydocker's `sidePanelChildren` divides
    // the height of its side section.
    let heights: Vec<u16> = if column.height < PANEL_SQUASH_ROWS {
        let focused = Panel::of(view.followed);
        let others = u16::try_from(Panel::ALL.len() - 1).unwrap_or(u16::MAX);
        Panel::ALL
            .iter()
            .map(|&panel| {
                if panel == focused {
                    column.height.saturating_sub(others)
                } else {
                    1
                }
            })
            .collect()
    } else {
        // Each other panel's rows and its border, at least one row inside it.
        let wants: Vec<u16> = Panel::ALL
            .iter()
            .zip(view.rows)
            .filter(|&(&panel, _)| panel != Panel::Settings)
            .map(|(_, rows)| {
                u16::try_from(rows.max(1))
                    .unwrap_or(u16::MAX)
                    .saturating_add(2)
            })
            .collect();
        let mut heights = vec![SETTINGS_ROWS];
        heights.extend(water_fill(
            &wants,
            column.height.saturating_sub(SETTINGS_ROWS),
        ));
        heights
    };
    let mut top = column.y;
    std::array::from_fn(|index| {
        let height = heights[index];
        let panel = Rect {
            y: top,
            height,
            ..column
        };
        top = top.saturating_add(height);
        panel
    })
}

/// The heights of boxes that want `wants` rows in `rows`, as lazygit's
/// `shrinkToContentSidePanelBoxes` shares them without weights: a box that wants no more than its
/// equal share of what is left gets what it wants, again until none does, and the rest share what
/// is left equally; when every box gets what it wants, the boxes share what is left equally. A
/// share's odd rows go one each to the boxes from the first.
fn water_fill(wants: &[u16], rows: u16) -> Vec<u16> {
    let mut heights: Vec<Option<u16>> = vec![None; wants.len()];
    let mut left = rows;
    loop {
        let open = heights.iter().filter(|height| height.is_none()).count();
        let Ok(open) = u16::try_from(open) else {
            break;
        };
        if open == 0 {
            break;
        }
        let mut capped = false;
        for (height, &want) in heights.iter_mut().zip(wants) {
            // Compared as lazygit does, with no rounding: `want * open <= left`.
            if height.is_none() && u32::from(want) * u32::from(open) <= u32::from(left) {
                *height = Some(want);
                capped = true;
            }
        }
        if !capped {
            break;
        }
        left = rows.saturating_sub(heights.iter().flatten().sum());
    }
    let open = heights.iter().filter(|height| height.is_none()).count();
    // With every box capped, the rows left over go to all of them.
    let count = if open == 0 { wants.len() } else { open };
    let Ok(count) = u16::try_from(count) else {
        return wants.to_vec();
    };
    if count == 0 {
        return Vec::new();
    }
    let (share, mut odd) = (left / count, left % count);
    heights
        .iter()
        .map(|height| {
            let base = height.unwrap_or(0);
            if open > 0 && height.is_some() {
                return base;
            }
            let extra = u16::from(odd > 0);
            odd = odd.saturating_sub(1);
            base + share + extra
        })
        .collect()
}

/// Where a pop-up of `lines` lines and its border goes in `area`: 80 columns wide, or 2 fewer
/// than `area` when it has fewer than 82, as tall as its lines and its border, at most three
/// quarters of `area`'s rows, and centered.
pub(crate) fn popup(area: Rect, lines: usize) -> Rect {
    let width = POPUP_WIDTH.min(area.width.saturating_sub(2));
    let room = usize::from((area.height * 3 / 4).saturating_sub(2));
    let height = u16::try_from(lines.min(room) + 2).unwrap_or(u16::MAX);
    Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    }
}
