use ratatui::layout::Rect;

use crate::layout::{Arrangement, ScreenMode, View, Zoom, arrange, columns, popup, zoom};
use crate::panes::Focus;
use crate::sections::Section;

/// The panels' column, at `x` and `width`, from `heights` down from `y`.
fn column(x: u16, y: u16, width: u16, heights: [u16; 6]) -> [Rect; 6] {
    let mut top = y;
    heights.map(|height| {
        let panel = Rect::new(x, top, width, height);
        top += height;
        panel
    })
}

#[test]
fn arrange_follows_the_terminal() {
    // Each panel holds one row, so each wants 3 rows with its border; Settings keeps its 3.
    let rows = [
        (
            "80x24",
            (80, 24),
            Arrangement {
                panels: column(0, 0, 26, [3, 4, 4, 4, 4, 4]),
                main: Rect::new(26, 0, 54, 23),
                bottom: Rect::new(0, 23, 80, 1),
            },
        ),
        (
            "60x15, squashed",
            (60, 15),
            Arrangement {
                panels: column(0, 0, 20, [1, 1, 9, 1, 1, 1]),
                main: Rect::new(20, 0, 40, 14),
                bottom: Rect::new(0, 14, 60, 1),
            },
        ),
        (
            "84x46, stacked, squashed",
            (84, 46),
            Arrangement {
                panels: column(0, 0, 84, [1, 1, 10, 1, 1, 1]),
                main: Rect::new(0, 15, 84, 30),
                bottom: Rect::new(0, 45, 84, 1),
            },
        ),
        (
            "85x46, side by side",
            (85, 46),
            Arrangement {
                panels: column(0, 0, 28, [3, 9, 9, 8, 8, 8]),
                main: Rect::new(28, 0, 57, 45),
                bottom: Rect::new(0, 45, 85, 1),
            },
        ),
        (
            "84x45, side by side",
            (84, 45),
            Arrangement {
                panels: column(0, 0, 28, [3, 9, 8, 8, 8, 8]),
                main: Rect::new(28, 0, 56, 44),
                bottom: Rect::new(0, 44, 84, 1),
            },
        ),
    ];
    let view = View {
        followed: Section::Agents,
        main_focused: false,
        rows: [1; 6],
        mode: ScreenMode::Normal,
    };
    for (row, (width, height), expected) in rows {
        assert_eq!(
            arrange(Rect::new(0, 0, width, height), &view),
            expected,
            "{row}"
        );
    }
}

#[test]
fn a_pop_up_is_centered_and_as_tall_as_its_lines() {
    let rows = [
        ("80x24, 5 lines", (80, 24, 5), Rect::new(1, 8, 78, 7)),
        ("120x40, 50 lines", (120, 40, 50), Rect::new(20, 5, 80, 30)),
        ("60x15, 3 lines", (60, 15, 3), Rect::new(1, 5, 58, 5)),
        (
            "120x40, usize::MAX lines",
            (120, 40, usize::MAX),
            Rect::new(20, 5, 80, 30),
        ),
    ];
    for (row, (width, height, lines), expected) in rows {
        assert_eq!(
            popup(Rect::new(0, 0, width, height), lines),
            expected,
            "{row}"
        );
    }
}

#[test]
fn panels_fit_their_rows() {
    // Each row: the column's rows, each panel's rows from Settings to Secrets, the section with
    // the focus, and the heights.
    let rows = [
        (
            "few rows all fit",
            38,
            [1, 12, 4, 1, 2, 3],
            Section::Agents,
            [3, 15, 7, 4, 4, 5],
        ),
        (
            "settings_fixed",
            30,
            [1, 12, 12, 12, 12, 12],
            Section::Agents,
            [3, 6, 6, 5, 5, 5],
        ),
        (
            "eighty_by_twenty_four",
            23,
            [1, 1, 1, 1, 1, 1],
            Section::Agents,
            [3, 4, 4, 4, 4, 4],
        ),
        (
            "sessions overflow",
            26,
            [1, 12, 3, 1, 1, 1],
            Section::Agents,
            [3, 9, 5, 3, 3, 3],
        ),
        (
            "two overflow",
            26,
            [1, 12, 12, 1, 1, 1],
            Section::Agents,
            [3, 7, 7, 3, 3, 3],
        ),
        (
            "an odd share goes from the top",
            28,
            [1, 12, 12, 12, 1, 1],
            Section::Agents,
            [3, 7, 6, 6, 3, 3],
        ),
        (
            "eighteen_rows",
            18,
            [1, 5, 5, 5, 5, 5],
            Section::Agents,
            [3, 3, 3, 3, 3, 3],
        ),
        (
            "seventeen_rows",
            17,
            [1, 5, 5, 5, 5, 5],
            Section::Agents,
            [1, 1, 12, 1, 1, 1],
        ),
        (
            "seventeen rows, the Harnesses tab",
            17,
            [1, 5, 5, 5, 5, 5],
            Section::Harnesses,
            [1, 1, 1, 12, 1, 1],
        ),
        (
            "seventeen rows, Settings focused",
            17,
            [1, 5, 5, 5, 5, 5],
            Section::Settings,
            [12, 1, 1, 1, 1, 1],
        ),
    ];
    for (row, height, panel_rows, followed, heights) in rows {
        // One row of the terminal is the bottom line.
        let area = Rect::new(0, 0, 120, height + 1);
        let view = View {
            followed,
            main_focused: false,
            rows: panel_rows,
            mode: ScreenMode::Normal,
        };
        let panels = arrange(area, &view).panels;
        assert_eq!(panels.map(|panel| panel.height), heights, "{row}");
        assert_eq!(panels, column(0, 0, 40, heights), "{row}");
    }
}

#[test]
fn screen_modes_arrange_the_focus() {
    let none = Rect::default();
    let only = |at: usize, panel: Rect| {
        let mut panels = [none; 6];
        panels[at] = panel;
        panels
    };
    // Each row: the terminal, the mode, whether the main pane has the focus, and where the panels
    // and the main pane go; Agents is the followed panel.
    let rows = [
        (
            "half, a panel",
            (120, 36, ScreenMode::Half, false),
            (only(2, Rect::new(0, 0, 60, 35)), Rect::new(60, 0, 60, 35)),
        ),
        (
            "half, the main pane",
            (120, 36, ScreenMode::Half, true),
            ([none; 6], Rect::new(0, 0, 120, 35)),
        ),
        (
            "full, a panel",
            (120, 36, ScreenMode::Full, false),
            (only(2, Rect::new(0, 0, 120, 35)), none),
        ),
        (
            "full, the main pane",
            (120, 36, ScreenMode::Full, true),
            ([none; 6], Rect::new(0, 0, 120, 35)),
        ),
        (
            "half, stacked, a panel",
            (80, 50, ScreenMode::Half, false),
            (only(2, Rect::new(0, 0, 80, 24)), Rect::new(0, 24, 80, 25)),
        ),
        (
            "half, stacked, the main pane",
            (80, 50, ScreenMode::Half, true),
            ([none; 6], Rect::new(0, 0, 80, 49)),
        ),
    ];
    for (row, (width, height, mode, main_focused), (panels, main)) in rows {
        let view = View {
            followed: Section::Agents,
            main_focused,
            rows: [1; 6],
            mode,
        };
        assert_eq!(
            arrange(Rect::new(0, 0, width, height), &view),
            Arrangement {
                panels,
                main,
                bottom: Rect::new(0, height - 1, width, 1),
            },
            "{row}"
        );
    }
}

#[test]
fn columns_follow_the_panels_width() {
    use ScreenMode::{Full, Half, Normal};
    let rows = [
        ((Normal, 24), Normal),
        ((Normal, 57), Normal),
        ((Normal, 58), Half),
        ((Normal, 77), Half),
        ((Normal, 78), Full),
        ((Half, 24), Half),
        ((Half, 78), Full),
        ((Full, 24), Full),
    ];
    for ((mode, width), expected) in rows {
        assert_eq!(columns(mode, width), expected, "{mode:?} at {width}");
    }
}

#[test]
fn the_main_pane_zooms_in_two_steps() {
    use ScreenMode::{Full, Half, Normal};
    let panel = Focus::Panel(Section::Agents);
    // Each row: the mode, the focus, then what `+` and `_` give and the keys that change it.
    let rows = [
        ("normal, a panel", (Normal, panel), (Half, Normal, Zoom::In)),
        ("half, a panel", (Half, panel), (Full, Normal, Zoom::InOut)),
        ("full, a panel", (Full, panel), (Full, Half, Zoom::Out)),
        (
            "normal, the main pane",
            (Normal, Focus::Main),
            (Half, Normal, Zoom::In),
        ),
        (
            "half, the main pane",
            (Half, Focus::Main),
            (Half, Normal, Zoom::Out),
        ),
        (
            "full, the main pane",
            (Full, Focus::Main),
            (Full, Normal, Zoom::Out),
        ),
    ];
    for (row, (mode, focus), expected) in rows {
        assert_eq!(
            (mode.next(focus), mode.previous(focus), zoom(mode, focus)),
            expected,
            "{row}"
        );
    }
}
