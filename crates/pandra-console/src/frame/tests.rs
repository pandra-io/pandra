use ratatui::Terminal;
use ratatui::backend::TestBackend;

use crate::layout::ScreenMode;
use crate::style::{Coloring, Styles};
use crate::testing::lines;

#[test]
fn a_long_pop_up_title_keeps_its_words_and_its_names_end() {
    // A terminal of 42 columns gives a pop-up of 40.
    let mut terminal = Terminal::new(TestBackend::new(42, 10)).expect("a test terminal");
    let styles = Styles::new(Coloring::Off);
    terminal
        .draw(|frame| {
            super::popup(
                frame,
                &crate::text::Naming::new(
                    "Set up ",
                    ". (/tmp/x/a-rather-long-path/of/a/project)",
                    "",
                ),
                |_| 1,
                None,
                &styles,
                |_, _| {},
            );
        })
        .expect("draw");
    let shown = lines(terminal.backend().buffer());
    let top = shown
        .iter()
        .find(|line| line.contains('┏'))
        .expect("the pop-up's top border");
    let border: String = top.trim().to_owned();
    assert_eq!(border.chars().count(), 40, "{border}");
    assert_eq!(border, "┏Set up . (…her-long-path/of/a/project)┓");
}

/// The bottom line `bottom` draws on a terminal of `width` columns, with color off.
fn bottom_text(width: u16, bottom: &super::Bottom<'_>) -> String {
    use ratatui::layout::Rect;

    let styles = Styles::new(Coloring::Off);
    let mut terminal = Terminal::new(TestBackend::new(width, 1)).expect("a test terminal");
    terminal
        .draw(|frame| super::bottom(frame, Rect::new(0, 0, width, 1), bottom, &styles))
        .expect("draw");
    lines(terminal.backend().buffer())[0].trim_end().to_owned()
}

/// A panel's keys, with labels only.
fn panel_keys(keys: &[(&'static str, &'static str)]) -> Vec<crate::screen::KeyHint> {
    keys.iter()
        .map(|&(key, label)| crate::screen::KeyHint::new(key, label, "", ""))
        .collect()
}

#[test]
fn the_ways_back_start_the_line() {
    use super::{Back, Bottom};

    let keys = panel_keys(&[("enter", "open"), ("s", "setup")]);
    let rows = [
        (
            "after a link",
            Back::To("research-assistant"),
            Some("MCP configurations"),
            "← MCP configurations · esc back to research-assistant · enter open · s setup · tab next panel · + zoom in · ? keys · q quit",
        ),
        (
            "a main pane no link led to",
            Back::ToPanel("Agents"),
            None,
            "esc back to Agents · enter open · s setup · tab next panel · + zoom in · ? keys · q quit",
        ),
    ];
    for (row, back, up, want) in rows {
        let bottom = Bottom {
            notice: None,
            filter: None,
            kept: None,
            keys: &keys,
            console: true,
            back,
            up,
            mode: ScreenMode::Normal,
        };
        assert_eq!(bottom_text(200, &bottom), want, "{row}");
    }
}

/// The line a panel with `keys` and no way back gives in `mode` on `width` columns.
fn panel_line(keys: &[crate::screen::KeyHint], mode: ScreenMode, width: u16) -> String {
    let bottom = super::Bottom {
        notice: None,
        filter: None,
        kept: None,
        keys,
        console: true,
        back: super::Back::No,
        up: None,
        mode,
    };
    bottom_text(width, &bottom)
}

#[test]
fn zoom_hints_follow_the_mode() {
    let keys = panel_keys(&[("enter", "open")]);
    let rows = [
        (
            ScreenMode::Normal,
            "enter open · tab next panel · + zoom in · ? keys · q quit",
        ),
        (
            ScreenMode::Half,
            "enter open · tab next panel · +/_ zoom in/out · ? keys · q quit",
        ),
        (
            ScreenMode::Full,
            "enter open · tab next panel · _ zoom out · ? keys · q quit",
        ),
    ];
    for (mode, want) in rows {
        assert_eq!(panel_line(&keys, mode, 200), want, "{mode:?}");
    }
}

#[test]
fn a_narrow_line_keeps_the_way_back_from_a_zoomed_mode() {
    // The Agents panel's keys.
    let keys = panel_keys(&[
        ("enter", "open"),
        ("s", "setup"),
        ("r", "run"),
        ("d", "dry run"),
        ("p", "pull"),
        ("x", "remove"),
    ]);
    let rows = [
        (
            ScreenMode::Normal,
            100,
            "enter open · s setup · r run · d dry run · p pull · x remove · tab next panel · ? keys · q quit",
        ),
        (
            ScreenMode::Half,
            100,
            "enter open · s setup · r run · d dry run · p pull · x remove · +/_ zoom in/out · ? keys · q quit",
        ),
        (
            ScreenMode::Full,
            100,
            "enter open · s setup · r run · d dry run · p pull · x remove · _ zoom out · ? keys · q quit",
        ),
        // `+ zoom in` alone would fit, but the pair is left out whole.
        (
            ScreenMode::Half,
            90,
            "enter open · s setup · r run · d dry run · p pull · x remove · ? keys · q quit",
        ),
    ];
    for (mode, width, want) in rows {
        assert_eq!(panel_line(&keys, mode, width), want, "{mode:?} on {width}");
    }
}

#[test]
fn back_to_a_long_name_keeps_the_panels_keys() {
    use super::{Back, Bottom};

    let keys = panel_keys(&[
        ("enter", "open"),
        ("s", "setup"),
        ("r", "run"),
        ("d", "dry run"),
        ("p", "pull"),
    ]);
    let name = ". (~/src/github.com/some-organization/a-rather-long-repository-name/notifier)";
    let rows = [
        (
            154,
            "← MCP configurations · esc back to . (…y-name/notifier) · enter open · s setup · r run · d dry run · p pull · tab next panel · + zoom in · ? keys · q quit",
        ),
        // Both names are cut to 20, so + zoom in goes first.
        (
            153,
            "← MCP configurations · esc back to . (…y-name/notifier) · enter open · s setup · r run · d dry run · p pull · tab next panel · ? keys · q quit",
        ),
        // Then the next panel's key.
        (
            141,
            "← MCP configurations · esc back to . (…y-name/notifier) · enter open · s setup · r run · d dry run · p pull · ? keys · q quit",
        ),
        // Then the way up.
        (
            124,
            "esc back to . (…y-name/notifier) · enter open · s setup · r run · d dry run · p pull · ? keys · q quit",
        ),
        (
            110,
            "esc back to . (…y-name/notifier) · enter open · s setup · r run · d dry run · p pull · ? keys · q quit",
        ),
        // Then the panel's keys, from the last.
        (
            100,
            "esc back to . (…y-name/notifier) · enter open · s setup · r run · d dry run · ? keys · q quit",
        ),
        (
            65,
            "esc back to . (…y-name/notifier) · enter open · ? keys · q quit",
        ),
        (60, "esc back to . (…y-name/notifier) · ? keys · q quit"),
        // Only then the name is cut further.
        (40, "esc back to . (…ifier) · ? keys · q quit"),
    ];
    for (width, want) in rows {
        let bottom = Bottom {
            notice: None,
            filter: None,
            kept: None,
            keys: &keys,
            console: true,
            back: Back::To(name),
            up: Some("MCP configurations"),
            mode: ScreenMode::Normal,
        };
        assert_eq!(bottom_text(width, &bottom), want, "{width}");
    }
}

#[test]
fn only_the_current_tab_is_colored() {
    use ratatui::layout::Rect;
    use ratatui::style::{Color, Modifier};

    use super::{Border, Tabs};

    let styles = Styles::new(Coloring::On);
    let names = ["Details", "Log"];
    // Each row: the title, and where its tabs start: the main pane's and a panel's.
    for (row, lead) in [("the main pane", ""), ("a panel", "[3] ")] {
        let mut terminal = Terminal::new(TestBackend::new(40, 5)).expect("a test terminal");
        terminal
            .draw(|frame| {
                let area = Rect::new(0, 0, 40, 5);
                let tabs = Tabs {
                    names: &names,
                    current: Some(0),
                };
                if lead.is_empty() {
                    super::main(frame, area, tabs, Border::Focused, &styles);
                } else {
                    super::panel(frame, area, 3, tabs, None, Border::Focused, &styles);
                }
            })
            .expect("draw");
        let buffer = terminal.backend().buffer();
        let start = u16::try_from(1 + lead.len()).expect("a column");
        for x in start..start + 7 {
            let cell = &buffer[(x, 0)];
            assert_eq!(cell.fg, Color::Green, "{row}: {x} {:?}", cell.symbol());
            assert!(cell.modifier.contains(Modifier::BOLD), "{row}: {x}");
        }
        for x in start + 7..start + 13 {
            let cell = &buffer[(x, 0)];
            assert_eq!(cell.fg, Color::Reset, "{row}: {x} {:?}", cell.symbol());
        }
    }
}

#[test]
fn a_typed_filter_keeps_the_cursor_on_the_line() {
    use ratatui::crossterm::event::KeyCode;
    use ratatui::layout::Rect;

    use crate::testing::key;
    use crate::widgets::typed::Typed;

    let long = "a".repeat(40);
    let wide = format!("{}界", "a".repeat(51));
    // Each row: the filter's text and the ← pressed, the width, then the line, the cursor's
    // column, and the cell under it.
    let rows = [
        (
            "after its words",
            "notes",
            2,
            100,
            "filter: notes".to_owned(),
            11,
            "e",
        ),
        (
            "a filter longer than the line",
            long.as_str(),
            0,
            30,
            format!("filter: …{}", "a".repeat(20)),
            29,
            " ",
        ),
        // The two cells of `界` are kept for it, or the line would drop it from its last cell.
        (
            "a wide character under the cursor",
            wide.as_str(),
            1,
            60,
            format!("filter: …{}界", "a".repeat(49)),
            58,
            "界",
        ),
    ];
    for (row, text, lefts, width, want, column, under) in rows {
        let mut filter = Typed::new(text);
        for _ in 0..lefts {
            filter.edit(key(KeyCode::Left));
        }
        let bottom = super::Bottom {
            notice: None,
            filter: Some(&filter),
            kept: None,
            keys: &[],
            console: false,
            back: super::Back::No,
            up: None,
            mode: ScreenMode::Normal,
        };
        let styles = Styles::new(Coloring::Off);
        let mut terminal = Terminal::new(TestBackend::new(width, 1)).expect("a test terminal");
        terminal
            .draw(|frame| super::bottom(frame, Rect::new(0, 0, width, 1), &bottom, &styles))
            .expect("draw");
        let backend = terminal.backend();
        let line = lines(backend.buffer())[0].trim_end().to_owned();
        let cursor = backend.cursor_visible().then(|| {
            let at = backend.cursor_position();
            (at.x, backend.buffer()[at].symbol().to_owned())
        });
        assert_eq!(
            (line, cursor),
            (want, Some((column, under.to_owned()))),
            "{row}"
        );
    }
}
