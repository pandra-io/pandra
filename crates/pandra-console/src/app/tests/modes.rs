//! The screen modes and their keys.

use ratatui::crossterm::event::KeyCode;

use crate::app::App;
use crate::layout::ScreenMode;
use crate::panes::Focus;
use crate::sections::{Panel, Section};
use crate::style::Coloring;
use crate::testing::{
    Sandbox, drawn, focus_panel, idle, key, lines, main_lines_at, notifier, open_main, text,
    type_text,
};

#[test]
fn plus_and_underscore_change_the_mode() {
    let sandbox = Sandbox::new();
    let mut app = sandbox.app(Coloring::On);
    let rows = [
        ("+", '+', ScreenMode::Half),
        ("+ again", '+', ScreenMode::Full),
        ("+ at full", '+', ScreenMode::Full),
        ("_", '_', ScreenMode::Half),
        ("_ again", '_', ScreenMode::Normal),
        ("_ at normal", '_', ScreenMode::Normal),
    ];
    for (row, pressed, mode) in rows {
        app.key(key(KeyCode::Char(pressed)));
        assert_eq!(app.mode, mode, "{row}");
    }
    // The mode stays while the focus moves.
    app.key(key(KeyCode::Char('+')));
    app.key(key(KeyCode::Char('3')));
    assert_eq!(app.mode, ScreenMode::Half, "after 3");
}

#[test]
fn zoom_hints_show_in_each_mode() {
    let sandbox = Sandbox::new();
    let mut app = sandbox.app(Coloring::Off);
    // Each row: the key pressed, and the zoom hint the line shows.
    let rows = [
        ("normal", None, "tab next panel · + zoom in · "),
        ("half", Some('+'), "tab next panel · +/_ zoom in/out · "),
        ("full", Some('+'), "tab next panel · _ zoom out · "),
    ];
    for (row, pressed, shown) in rows {
        if let Some(pressed) = pressed {
            app.key(key(KeyCode::Char(pressed)));
        }
        let bottom = lines(&drawn(&mut app, 200, 40))[39].clone();
        assert!(bottom.contains(shown), "{row}: {bottom}");
        assert!(bottom.ends_with("? keys · q quit"), "{row}: {bottom}");
    }
}

#[test]
fn every_zoom_key_the_line_offers_changes_the_screen() {
    let sandbox = notifier("");
    let mut app = sandbox.app(Coloring::Off);
    open_main(&mut app);
    assert_eq!(app.panes.focus(), Focus::Main);
    // The main pane's frame and the bottom line, on a terminal wide enough for every hint.
    let screen = |app: &mut App| {
        let shown = text(&drawn(app, 200, 40));
        let bottom = lines(&drawn(app, 200, 40))[39].clone();
        (shown, bottom)
    };
    let (normal, hint) = screen(&mut app);
    assert!(hint.contains("· + zoom in ·"), "normal: {hint}");
    app.key(key(KeyCode::Char('+')));
    let (half, hint) = screen(&mut app);
    assert_ne!(half, normal, "+ in normal");
    assert_eq!(app.mode, ScreenMode::Half);
    assert!(hint.contains("· _ zoom out ·"), "half: {hint}");
    // `+` is not offered in half, and changes nothing there.
    app.key(key(KeyCode::Char('+')));
    assert_eq!(app.mode, ScreenMode::Half, "+ in half");
    assert_eq!(screen(&mut app).0, half, "+ in half");
    app.key(key(KeyCode::Char('_')));
    assert_eq!(app.mode, ScreenMode::Normal, "_ in half");
    assert_ne!(screen(&mut app).0, half, "_ in half");
    // Full, reached from a panel, goes back to normal in one step from the main pane.
    app.key(key(KeyCode::Esc));
    app.key(key(KeyCode::Char('+')));
    app.key(key(KeyCode::Char('+')));
    open_main(&mut app);
    assert_eq!(
        (app.mode, app.panes.focus()),
        (ScreenMode::Full, Focus::Main)
    );
    let (full, hint) = screen(&mut app);
    assert!(hint.contains("· _ zoom out ·"), "full: {hint}");
    app.key(key(KeyCode::Char('_')));
    assert_eq!(app.mode, ScreenMode::Normal, "_ in full");
    assert_ne!(screen(&mut app).0, full, "_ in full");
}

#[test]
fn a_pop_up_takes_plus() {
    let sandbox = Sandbox::new();
    let mut app = sandbox.app(Coloring::On);
    app.key(key(KeyCode::Char('?')));
    assert!(!app.stack.is_empty(), "the keys pop-up");
    app.key(key(KeyCode::Char('+')));
    assert_eq!(app.mode, ScreenMode::Normal);
}

#[test]
fn half_mode_keeps_its_arrangement_on_a_short_terminal() {
    let sandbox = Sandbox::new();
    let mut app = sandbox.app(Coloring::Off);
    app.key(key(KeyCode::Char('+')));
    // 15 rows, the fewest the console draws on, leave a column of 14, which squashes the panels
    // in the normal mode.
    let shown = lines(&drawn(&mut app, 80, 15));
    assert!(shown[0].starts_with("┏[2] Agents"), "{shown:#?}");
    assert!(shown[13].starts_with("┗"), "{shown:#?}");
    for title in [
        "[0] Settings",
        "[1] Sessions",
        "[3] Targets",
        "[4] MCP",
        "[5] Secrets",
    ] {
        assert!(
            !shown.iter().any(|line| line.contains(title)),
            "{title}: {shown:#?}"
        );
    }
}

/// The rows of the panels' bottom borders down the terminal's first column.
fn bottom_borders(app: &mut App, width: u16, height: u16) -> Vec<u16> {
    let buffer = drawn(app, width, height);
    (0..height)
        .filter(|&y| matches!(buffer[(0, y)].symbol(), "└" | "┗"))
        .collect()
}

#[test]
fn the_targets_panel_keeps_its_height_on_either_tab() {
    let sandbox = Sandbox::new();
    sandbox.config("[targets.work]\nharness = \"claude-code\"\n");
    let mut app = sandbox.app(Coloring::Off);
    focus_panel(&mut app, Section::Targets);
    let before = bottom_borders(&mut app, 120, 40);
    app.key(key(KeyCode::Char(']')));
    idle(&mut app);
    assert_eq!(app.panes.shown(Panel::Targets), Section::Harnesses);
    assert_eq!(bottom_borders(&mut app, 120, 40), before);
}

#[test]
fn a_filter_moves_no_border() {
    let sandbox = Sandbox::new();
    for name in ["alpha", "beta", "gamma", "delta"] {
        sandbox.project(name, "");
    }
    let mut app = sandbox.app(Coloring::Off);
    focus_panel(&mut app, Section::Agents);
    let before = bottom_borders(&mut app, 120, 40);
    type_text(&mut app, "/gam");
    assert_eq!(
        app.panes.panel(Section::Agents).screen.position(),
        Some((1, 1))
    );
    assert_eq!(bottom_borders(&mut app, 120, 40), before);
}

#[test]
fn a_wide_normal_panel_shows_more_columns() {
    let sandbox = Sandbox::new();
    let _harness = sandbox.harness();
    sandbox.project("notifier", "");
    let mut app = sandbox.app(Coloring::Off);
    idle(&mut app);
    // Each terminal, and whether the agent's row shows its harness and its origin.
    let rows = [
        ("200 by 40, the half set", (200, 40), (true, false)),
        ("100 by 40, the normal set", (100, 40), (false, false)),
        ("80 by 46, stacked, the full set", (80, 46), (true, true)),
    ];
    for (row, (width, height), expected) in rows {
        let shown = lines(&drawn(&mut app, width, height));
        // The Agents panel's row, focused, not the package's `Name` in the main pane.
        let agent = shown
            .iter()
            .find(|line| line.contains("┃notifier"))
            .unwrap_or_else(|| panic!("{row}: {shown:#?}"));
        assert_eq!(
            (agent.contains("claude-code"), agent.contains("local")),
            expected,
            "{row}: {agent}"
        );
    }
}

#[test]
fn fitting_the_columns_keeps_the_selection_and_the_main_pane_together() {
    let sandbox = Sandbox::new();
    // `alpha`'s model, which only the half mode's set shows, holds the filter's word.
    sandbox.config(
        "[targets.alpha]\nharness = \"claude-code\"\nmodel = \"beta-model\"\n\n[targets.beta]\nharness = \"claude-code\"\n",
    );
    let mut app = sandbox.app(Coloring::Off);
    focus_panel(&mut app, Section::Targets);
    let _ = drawn(&mut app, 200, 40);
    type_text(&mut app, "/beta");
    app.key(key(KeyCode::Enter));
    idle(&mut app);
    let selected = |app: &App| match app.panes.panel(Section::Targets).screen.item() {
        Some(crate::item::Item::Part { name, .. }) => name,
        other => panic!("{other:?}"),
    };
    // Drawn once to fit the columns, then again once the main pane read what it shows.
    let main_shows_alpha = |app: &mut App, width| {
        let _ = drawn(app, width, 40);
        idle(app);
        main_lines_at(app, width, 40)
            .iter()
            .any(|line| line.contains("beta-model"))
    };
    // Each width, then the selected target and whether the main pane shows `alpha`.
    let rows = [
        ("200, alpha kept and selected", 200, "alpha", true),
        ("100, alpha no longer kept", 100, "beta", false),
        ("200 again, beta stays selected", 200, "beta", false),
    ];
    for (row, width, target, alpha) in rows {
        let shown = main_shows_alpha(&mut app, width);
        assert_eq!((selected(&app).as_str(), shown), (target, alpha), "{row}");
    }
}
