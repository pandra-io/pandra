use ratatui::crossterm::event::KeyCode;
use ratatui::layout::Rect;

use crate::HandoffCommand;
use crate::app::{App, Outcome};
use crate::mouse::Wheel;
use crate::screen::{Action, KeyHint, Screen};
use crate::screens::keys::{KeysScreen, NAVIGATION_KEYS};
use crate::style::Coloring;
use crate::testing::{Sandbox, key, lines, popup_lines, render_screen};

/// A console in a sandbox with the agent `plain`, its keys pop-up open on the Agents panel.
fn keys_of_plain(sandbox: &Sandbox) -> App {
    sandbox.project("plain", "");
    let mut app = sandbox.app(Coloring::Off);
    app.key(key(KeyCode::Char('?')));
    app
}

/// The words of the box under the pop-up's rows, one space apart, in `rows`, the pop-up's lines.
fn box_text(rows: &[String]) -> String {
    let words: Vec<&str> = rows
        .iter()
        .filter_map(|row| row.strip_prefix('│'))
        .flat_map(|row| row.trim_end_matches('│').split_whitespace())
        .collect();
    words.join(" ")
}

/// `screen` drawn alone in an area of 60 by 30.
fn drawn(screen: &KeysScreen) -> Vec<String> {
    lines(&render_screen(screen, 60, 30, Coloring::Off))
}

/// The text of `row` after the mark of the selected row, which it must start with.
fn selected(row: &str) -> &str {
    row.strip_prefix("› ")
        .unwrap_or_else(|| panic!("not the selected row: {row}"))
        .trim()
}

/// `s` as the Agents panel lists it.
const SETUP: KeyHint = KeyHint::new(
    "s",
    "setup",
    "Set up this agent",
    "Asks every question of the agent's setup, then shows what the setup would write.",
);

#[test]
fn the_keys_pop_up_lists_the_focus_then_global_then_navigation() {
    let sandbox = Sandbox::new();
    let mut app = keys_of_plain(&sandbox);
    let rows = popup_lines(&mut app, 100, 40);
    let headings: Vec<&str> = rows
        .iter()
        .map(String::as_str)
        .filter(|row| ["Agents", "Global", "Navigation"].contains(row))
        .collect();
    assert_eq!(headings, ["Agents", "Global", "Navigation"], "{rows:#?}");
    let agents = rows.iter().position(|row| row == "Agents").expect("Agents");
    let global = rows.iter().position(|row| row == "Global").expect("Global");
    assert!(
        rows[agents..global]
            .iter()
            .any(|row| row.trim_start() == "s  Set up this agent"),
        "{rows:#?}"
    );
}

#[test]
fn the_box_explains_the_selected_key_and_names_its_command() {
    let pandra = ["pandra".to_owned()];
    let args = |reference: &str| Some(["config", "setup", reference].map(str::to_owned).to_vec());
    let mut screen = KeysScreen::new(
        "Agents",
        vec![(SETUP, args("ghcr.io/acme/notifier"))],
        NAVIGATION_KEYS,
        &pandra,
    );
    assert!(
        box_text(&drawn(&screen)).ends_with(
            "then shows what the setup would write. Same as: pandra config setup ghcr.io/acme/notifier"
        ),
        "{:#?}",
        drawn(&screen)
    );
    // The command on a row of its own, two columns deeper, so that it copies as it is.
    assert!(
        drawn(&screen)
            .iter()
            .any(|row| row.starts_with("│  pandra config setup ghcr.io/acme/notifier ")),
        "{:#?}",
        drawn(&screen)
    );
    // Down to `Global`'s `q`, past its heading and `e` and `?`.
    for _ in 0..3 {
        screen.handle(key(KeyCode::Down));
    }
    let shown = box_text(&drawn(&screen));
    assert_eq!(shown, "Closes the console. The commands: pandra --help");
    assert!(
        drawn(&screen)
            .iter()
            .any(|row| row.starts_with("│  pandra --help ")),
        "{:#?}",
        drawn(&screen)
    );
    // A reference that would act on the terminal is shown escaped.
    let screen = KeysScreen::new(
        "Agents",
        vec![(SETUP, args("x/\u{1b}[2J"))],
        NAVIGATION_KEYS,
        &pandra,
    );
    let shown = drawn(&screen).join("\n");
    assert!(shown.contains(r"'x/'$'\x1b''[2J'"), "{shown}");
    assert!(!shown.contains('\u{1b}'), "{shown}");
}

#[test]
fn enter_runs_the_selected_key() {
    let sandbox = Sandbox::new();
    let mut app = keys_of_plain(&sandbox);
    // From `enter` down past `s` and `r` to `d`.
    for _ in 0..3 {
        app.key(key(KeyCode::Down));
    }
    assert_eq!(
        app.key(key(KeyCode::Enter)),
        Outcome::Handoff(HandoffCommand::DryRun {
            reference: "plain".to_owned()
        })
    );
    assert!(app.stack.is_empty(), "the pop-up closed");
}

#[test]
fn enter_on_a_row_of_several_keys_does_nothing() {
    let mut screen = KeysScreen::new(
        "Agents",
        Vec::new(),
        NAVIGATION_KEYS,
        &["pandra".to_owned()],
    );
    // Past `Global`'s seven keys to `Navigation`'s `0-5`.
    for _ in 0..7 {
        screen.handle(key(KeyCode::Down));
    }
    assert!(
        drawn(&screen)
            .iter()
            .any(|row| row.contains("0-5  Focus a panel"))
    );
    assert!(matches!(screen.handle(key(KeyCode::Enter)), Action::None));
}

#[test]
fn the_box_names_the_consoles_global_options() {
    let sandbox = Sandbox::new();
    sandbox.project("plain", "");
    let mut app = sandbox.app(Coloring::Off);
    app.set_words(["pandra", "--config-file", "F"].map(str::to_owned).to_vec());
    app.key(key(KeyCode::Char('?')));
    app.key(key(KeyCode::Down));
    let shown = box_text(&popup_lines(&mut app, 100, 40));
    assert!(
        shown.ends_with("Same as: pandra --config-file F config setup plain"),
        "{shown}"
    );
}

#[test]
fn a_box_taller_than_the_pop_up_keeps_the_row_and_scrolls() {
    let reference = format!("ghcr.io/acme/{}/end", "a-long-name/".repeat(20));
    let args = Some(
        ["config", "setup", reference.as_str()]
            .map(str::to_owned)
            .to_vec(),
    );
    let mut screen = KeysScreen::new(
        "Agents",
        vec![(SETUP, args)],
        NAVIGATION_KEYS,
        &["pandra".to_owned()],
    );
    let drawn_in = |screen: &KeysScreen| lines(&render_screen(screen, 54, 6, Coloring::Off));
    let shown = drawn_in(&screen);
    assert_eq!(selected(&shown[0]), "s  Set up this agent", "{shown:#?}");
    for _ in 0..20 {
        screen.handle(key(KeyCode::PageDown));
    }
    let shown = drawn_in(&screen).join("\n");
    assert!(shown.contains("/end "), "{shown}");
}

#[test]
fn the_wheel_over_the_box_scrolls_it_and_over_the_rows_moves() {
    let reference = format!("ghcr.io/acme/{}/end", "a-long-name/".repeat(20));
    let args = Some(
        ["config", "setup", reference.as_str()]
            .map(str::to_owned)
            .to_vec(),
    );
    let mut screen = KeysScreen::new(
        "Agents",
        vec![(SETUP, args)],
        NAVIGATION_KEYS,
        &["pandra".to_owned()],
    );
    let area = Rect::new(0, 0, 54, 6);
    let drawn_in = |screen: &KeysScreen| lines(&render_screen(screen, 54, 6, Coloring::Off));
    // One row of keys, then the box from row 1: its border, three lines of text, its border.
    let before = drawn_in(&screen);
    screen.wheel_at(area, 10, 3, Wheel::Down);
    let after = drawn_in(&screen);
    assert_eq!(selected(&after[0]), "s  Set up this agent", "{after:#?}");
    assert_eq!(after[2], before[4], "{before:#?}\n{after:#?}");
    screen.wheel_at(area, 10, 0, Wheel::Down);
    let after = drawn_in(&screen);
    assert_eq!(
        selected(&after[0]),
        "e  Edit the configuration file",
        "{after:#?}"
    );
}

#[test]
fn enter_on_a_screen_mode_row_presses_its_key() {
    // Each row: the moves down from `Global`'s `e`, and the key the row presses.
    for (moves, pressed) in [(3, '+'), (4, '_')] {
        let mut screen = KeysScreen::new(
            "Agents",
            Vec::new(),
            NAVIGATION_KEYS,
            &["pandra".to_owned()],
        );
        for _ in 0..moves {
            screen.handle(key(KeyCode::Down));
        }
        assert!(
            matches!(screen.handle(key(KeyCode::Enter)), Action::Press(typed) if typed == key(KeyCode::Char(pressed))),
            "{pressed}"
        );
    }
}

#[test]
fn the_keys_pop_up_keeps_one_height() {
    let sandbox = Sandbox::new();
    let mut app = keys_of_plain(&sandbox);
    let mut shown = std::collections::BTreeSet::new();
    // Every row, the one whose explanation wraps to the most lines included: on a terminal where
    // the pop-up is as tall as its lines, its area, and at 80 by 40, where it is cut, the row of
    // the box's top border.
    for _ in 0..40 {
        crate::testing::drawn(&mut app, 80, 80);
        let tall = app.areas().popup.map(|(outer, _)| outer);
        let rows = lines(&crate::testing::drawn(&mut app, 80, 40));
        let border = rows.iter().position(|row| row.chars().nth(3) == Some('┌'));
        shown.insert(format!("{tall:?} {border:?}"));
        app.key(key(KeyCode::Down));
    }
    assert_eq!(shown.len(), 1, "{shown:?}");
}

#[test]
fn the_selected_key_is_marked() {
    let mut screen = KeysScreen::new(
        "Agents",
        vec![(SETUP, None)],
        NAVIGATION_KEYS,
        &["pandra".to_owned()],
    );
    let setup = |rows: &[String]| -> String {
        rows.iter()
            .find(|row| row.ends_with("Set up this agent"))
            .cloned()
            .unwrap_or_else(|| panic!("no row of s: {rows:#?}"))
    };
    let rows = drawn(&screen);
    assert!(setup(&rows).starts_with("› "), "{rows:#?}");
    assert_eq!(rows.iter().filter(|row| row.starts_with("› ")).count(), 1);
    screen.handle(key(KeyCode::Down));
    let rows = drawn(&screen);
    assert!(setup(&rows).starts_with("  "), "{rows:#?}");
    assert_eq!(rows.iter().filter(|row| row.starts_with("› ")).count(), 1);
}

/// Moves down the main pane, from its first row, to the row whose first cell is `label`.
fn select_main_row(app: &mut App, label: &str) {
    let at = crate::testing::main_lines(app)
        .iter()
        .position(|line| line.trim_start().split("  ").next() == Some(label))
        .unwrap_or_else(|| panic!("no row {label}"));
    for _ in 0..at {
        app.key(key(KeyCode::Down));
    }
}

/// What opens a console in a sandbox on a row of the main pane.
type Opens = fn(&Sandbox) -> App;

/// The console on the `Effort` row of the target `opus`, which sets it.
fn on_a_targets_effort(sandbox: &Sandbox) -> App {
    sandbox.config("[targets.opus]\nharness = \"claude-code\"\neffort = \"max\"\n");
    let mut app = sandbox.app(Coloring::Off);
    crate::testing::focus_panel(&mut app, crate::sections::Section::Targets);
    crate::testing::open_main(&mut app);
    select_main_row(&mut app, "Effort");
    app
}

/// The console on the `backend` row of the Settings panel's `Defaults` tab, which the file sets.
fn on_a_defaults_backend(sandbox: &Sandbox) -> App {
    sandbox.config("[defaults]\nbackend = \"vm\"\n");
    let mut app = sandbox.app(Coloring::Off);
    crate::testing::focus_panel(&mut app, crate::sections::Section::Settings);
    crate::testing::open_main(&mut app);
    select_main_row(&mut app, "backend");
    app
}

/// The console on the `Target` row of the agent `notifier`, which names its own target.
fn on_an_agents_own_target(sandbox: &Sandbox) -> App {
    sandbox.project("notifier", "");
    sandbox.config(
        "[targets.work]\nharness = \"claude-code\"\n\n[agents.notifier]\ntarget = \"work\"\n",
    );
    let mut app = sandbox.app(Coloring::Off);
    crate::testing::open_main(&mut app);
    select_main_row(&mut app, "Target");
    app
}

#[test]
fn the_box_names_a_keys_command_for_the_row() {
    // Each row: its name, what opens the console on the row, the key's row in the pop-up, and the
    // command the box names.
    let unset = " U  Unset this setting";
    let rows: [(&str, Opens, &str, &str); 4] = [
        (
            "target_effort",
            on_a_targets_effort,
            unset,
            "pandra config unset targets.opus.effort",
        ),
        (
            "own_target",
            on_an_agents_own_target,
            unset,
            "pandra config unset --agent notifier target",
        ),
        (
            "defaults_enter",
            on_a_defaults_backend,
            " enter  Change this setting",
            "pandra config set defaults.backend VALUE",
        ),
        (
            "defaults_unset",
            on_a_defaults_backend,
            unset,
            "pandra config unset defaults.backend",
        ),
    ];
    for (name, open, key_row, command) in rows {
        let sandbox = Sandbox::new();
        let mut app = open(&sandbox);
        app.key(key(KeyCode::Char('?')));
        let mut rows = popup_lines(&mut app, 100, 40);
        for _ in 0..30 {
            if rows
                .iter()
                .any(|row| row.starts_with('›') && row.ends_with(key_row))
            {
                break;
            }
            app.key(key(KeyCode::Down));
            rows = popup_lines(&mut app, 100, 40);
        }
        assert!(
            box_text(&rows).ends_with(&format!("Same as: {command}")),
            "{name}: {rows:#?}"
        );
    }
}

#[test]
fn navigation_lists_the_filter_only_where_a_panel_filters() {
    use crate::sections::Section;
    // Each row: the focused panel, and whether `/` filters it.
    for (section, filters) in [(Section::Agents, true), (Section::Settings, false)] {
        let sandbox = Sandbox::new();
        let mut app = sandbox.app(Coloring::Off);
        crate::testing::focus_panel(&mut app, section);
        app.key(key(KeyCode::Char('?')));
        let rows = popup_lines(&mut app, 100, 80);
        assert!(rows.iter().any(|row| row == "Navigation"), "{rows:#?}");
        let listed = rows
            .iter()
            .any(|row| row.trim_start().starts_with("/  Filter the panel"));
        assert_eq!(listed, filters, "{section:?}: {rows:#?}");
    }
}

#[test]
fn navigation_lists_the_paging_keys() {
    use ratatui::crossterm::event::{KeyEvent, KeyModifiers};

    let sandbox = Sandbox::new();
    let mut app = keys_of_plain(&sandbox);
    let rows = popup_lines(&mut app, 100, 80);
    let navigation = rows
        .iter()
        .position(|row| row == "Navigation")
        .expect("a Navigation heading");
    for listed in [
        "ctrl+f ctrl+b  Scroll the main pane a page",
        "ctrl+d ctrl+u  Scroll the main pane half a page",
    ] {
        assert!(
            rows[navigation..]
                .iter()
                .any(|row| row.trim_start() == listed),
            "{listed}: {rows:#?}"
        );
    }

    // Ctrl-D scrolls a box taller than the pop-up leaves it, as PgDn does.
    let reference = format!("ghcr.io/acme/{}/end", "a-long-name/".repeat(20));
    let args = Some(
        ["config", "setup", reference.as_str()]
            .map(str::to_owned)
            .to_vec(),
    );
    let mut app = sandbox.app(Coloring::Off);
    app.push(Box::new(KeysScreen::new(
        "Agents",
        vec![(SETUP, args)],
        NAVIGATION_KEYS,
        &["pandra".to_owned()],
    )));
    let top = box_text(&popup_lines(&mut app, 60, 15));
    assert!(!top.contains("/end"), "a box cut by the pop-up: {top}");
    app.key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
    let scrolled = box_text(&popup_lines(&mut app, 60, 15));
    assert_ne!(scrolled, top, "Ctrl-D scrolls the box");
}

#[test]
fn a_box_burst_that_turns_at_its_end_lands_as_single_keys() {
    const SHORT: KeyHint = KeyHint::new("x", "x", "Do x", "Does x.");
    let reference = format!("ghcr.io/acme/{}/end", "a-long-name/".repeat(20));
    let args = || {
        Some(
            ["config", "setup", reference.as_str()]
                .map(str::to_owned)
                .to_vec(),
        )
    };
    // Each row: the keys of the focus, and the `j` that select the long box after the frame.
    let rows = [
        ("its_own_box", vec![(SETUP, args())], 0),
        ("after_a_selection", vec![(SHORT, None), (SETUP, args())], 1),
    ];
    for (row, focus, moves) in rows {
        let mut screen = KeysScreen::new("Agents", focus, NAVIGATION_KEYS, &["pandra".to_owned()]);
        let drawn_in = |screen: &KeysScreen| lines(&render_screen(screen, 54, 6, Coloring::Off));
        drawn_in(&screen);
        // Past the box's end and a page back, with no frame between: a page above its end.
        for _ in 0..moves {
            screen.handle(key(KeyCode::Char('j')));
        }
        for _ in 0..20 {
            screen.handle(key(KeyCode::PageDown));
        }
        screen.handle(key(KeyCode::PageUp));
        let shown = drawn_in(&screen).join("\n");
        assert!(
            shown.contains("Set up"),
            "{row}: the long box's row: {shown}"
        );
        assert!(!shown.contains("/end "), "{row}: {shown}");
    }
}
