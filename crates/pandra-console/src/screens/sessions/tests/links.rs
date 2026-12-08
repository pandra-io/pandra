//! A session's rows that name a part: Enter opens it, and its value is underlined.

use pandra_protocol::SessionState;
use ratatui::crossterm::event::KeyCode;

use super::{detailed_session, listed, run_plain};
use crate::app::App;
use crate::style::Coloring;
use crate::testing::{Sandbox, key, wait_until};

/// Moves the main pane's selection to its row that starts with `label`.
fn select_main_row(app: &mut App, label: &str) {
    let lines = crate::testing::main_lines(app);
    let at = lines
        .iter()
        .position(|line| line.starts_with(&format!("{label} ")))
        .unwrap_or_else(|| panic!("no {label} row: {lines:#?}"));
    app.key(key(KeyCode::Home));
    for _ in 0..at {
        app.key(key(KeyCode::Down));
    }
}

#[test]
fn a_sessions_agent_target_and_harness_are_links() {
    use crate::item::Item;
    use crate::panes::Focus;
    use crate::sections::Section;
    let sandbox = Sandbox::new();
    sandbox.harness();
    let dir = sandbox.project("plain", "");
    sandbox
        .config("[targets.work]\nharness = \"claude-code\"\n\n[agents.plain]\ntarget = \"work\"\n");
    run_plain(&sandbox, &dir);
    let mut app = sandbox.app(Coloring::On);
    crate::testing::focus_panel(&mut app, Section::Sessions);
    crate::testing::open_main(&mut app);
    wait_until(&mut app, |shown| shown.contains("Harness home"));

    select_main_row(&mut app, "Agent");
    app.key(key(KeyCode::Enter));
    crate::testing::idle(&mut app);
    assert_eq!(app.panes.focus(), Focus::Main);
    assert_eq!(app.panes.followed(), Section::Agents);
    assert!(
        matches!(app.panes.panel(Section::Agents).screen.item(), Some(Item::Agent { reference, .. }) if reference == "plain"),
        "{:?}",
        app.panes.panel(Section::Agents).screen.item()
    );
    app.key(key(KeyCode::Esc));
    crate::testing::idle(&mut app);

    select_main_row(&mut app, "Target");
    app.key(key(KeyCode::Enter));
    crate::testing::idle(&mut app);
    assert!(
        matches!(app.panes.panel(Section::Targets).screen.item(), Some(Item::Part { name, .. }) if name == "work"),
        "{:?}",
        app.panes.panel(Section::Targets).screen.item()
    );
    app.key(key(KeyCode::Esc));
    crate::testing::idle(&mut app);

    select_main_row(&mut app, "Harness");
    app.key(key(KeyCode::Enter));
    crate::testing::idle(&mut app);
    assert_eq!(app.panes.followed(), Section::Harnesses);
    assert!(
        matches!(app.panes.panel(Section::Harnesses).screen.item(), Some(Item::Harness(row)) if row.in_use()),
        "{:?}",
        app.panes.panel(Section::Harnesses).screen.item()
    );
    app.key(key(KeyCode::Esc));
    crate::testing::idle(&mut app);

    // A target no longer in the file is no link.
    sandbox.config("");
    app.handed_back();
    crate::testing::idle(&mut app);
    select_main_row(&mut app, "Target");
    app.key(key(KeyCode::Enter));
    crate::testing::idle(&mut app);
    assert_eq!(app.panes.focus(), Focus::Main);
}

#[test]
fn a_sessions_links_are_underlined() {
    let sandbox = Sandbox::new();
    sandbox.harness();
    let dir = sandbox.project("plain", "");
    sandbox
        .config("[targets.work]\nharness = \"claude-code\"\n\n[agents.plain]\ntarget = \"work\"\n");
    run_plain(&sandbox, &dir);
    let mut app = sandbox.app(Coloring::Off);
    crate::testing::focus_panel(&mut app, crate::sections::Section::Sessions);
    crate::testing::open_main(&mut app);
    wait_until(&mut app, |shown| shown.contains("Harness home"));
    // Each row: its label, its value, and whether Enter on it opens a part.
    let rows = [
        ("Agent", "plain", true),
        ("Target", "work", true),
        ("Harness", "claude-code", true),
        ("Backend", "host", false),
    ];
    for (label, value, link) in rows {
        assert_eq!(
            crate::testing::underlined(&mut app, label, value),
            link,
            "{label}: {:#?}",
            crate::testing::main_lines(&mut app)
        );
    }
}

#[test]
fn a_target_listed_after_the_details_is_underlined_then() {
    use ratatui::style::Modifier;

    use crate::screen::Screen;

    let details = crate::screens::sessions::details::session_rows(&detailed_session());
    let target = details
        .rows
        .iter()
        .position(|cells| cells[0] == "Target")
        .expect("a Target row");
    let mut screen = crate::screens::sessions::SessionScreen::new(listed(
        "9f2c4e1a7b3d5c6e8f90a1b2c3d4e5f6",
        Some("review1"),
        "ghcr.io/acme/reviewer",
        pandra_protocol::HarnessKind::ClaudeCode,
        None,
        "2m",
        SessionState::Idle,
    ));
    screen.loaded(Ok(Box::new(details)));
    // Whether the first cell of the `Target` row's value, `work`, is underlined.
    let underlined = |screen: &crate::screens::sessions::SessionScreen| {
        let buffer = crate::testing::render_screen(screen, 80, 40, Coloring::Off);
        let y = u16::try_from(target).expect("a row");
        let line: String = (0..80).map(|x| buffer[(x, y)].symbol()).collect();
        let x = u16::try_from(line.find("work").expect("work")).expect("a column");
        buffer[(x, y)].modifier.contains(Modifier::UNDERLINED)
    };
    // No panel has listed the target yet.
    assert!(!underlined(&screen), "before the Targets panel loads");
    screen.learn(&crate::item::Known {
        targets: vec!["work".to_owned()],
        ..crate::item::Known::default()
    });
    assert!(underlined(&screen), "after the Targets panel loads");
}
