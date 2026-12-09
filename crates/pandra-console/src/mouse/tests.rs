use ratatui::crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;

use crate::app::{App, Outcome};
use crate::forms::picker::TargetPicker;
use crate::forms::shared::Sharing;
use crate::forms::target::{TargetEdit, TargetField};
use crate::forms::{Form, FormScreen};
use crate::mouse::Mouse;
use crate::panes::Focus;
use crate::sections::{Panel, Section};
use crate::style::Coloring;
use crate::testing::{Sandbox, cursor_line, drawn, idle, main_lines_at, settle, wait_until};

/// Two targets, `claude` and `work`, and two secrets, `s1` and `s2`.
const PARTS: &str = "[secrets.s1]\nenv = \"S1\"\n\n[secrets.s2]\nenv = \"S2\"\n\n[targets.claude]\nharness = \"claude-code\"\n\n[targets.work]\nharness = \"claude-code\"\n";

/// A console of [`PARTS`], drawn once at 120 by 40, where each panel without the focus shows its
/// rows.
fn console(sandbox: &Sandbox) -> App {
    sandbox.config(PARTS);
    let mut app = sandbox.app(Coloring::Off);
    drawn(&mut app, 120, 40);
    app
}

/// A press of the left button at `column` and `row`, after a frame of `width` by `height`.
fn press(app: &mut App, (width, height): (u16, u16), column: u16, row: u16) -> Option<Outcome> {
    drawn(app, width, height);
    app.mouse(event(MouseEventKind::Down(MouseButton::Left), column, row))
}

fn event(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

/// The outer area and the area inside the border of the panel of `section`, as the last frame
/// drew it.
fn panel(app: &App, section: Section) -> (Rect, Rect) {
    app.areas().panels[Panel::of(section).index()]
}

/// The title of the item the panel of `section` has selected.
fn selected(app: &App, section: Section) -> Option<String> {
    app.panes
        .panel(section)
        .screen
        .item()
        .map(|item| item.title())
}

#[test]
fn a_click_selects_a_row_and_a_second_click_opens_it() {
    let sandbox = Sandbox::new();
    let mut app = console(&sandbox);
    let (_, inner) = panel(&app, Section::Targets);
    assert!(press(&mut app, (120, 40), inner.x, inner.y).is_some());
    idle(&mut app);
    assert_eq!(app.panes.focus(), Focus::Panel(Section::Targets));
    assert_eq!(selected(&app, Section::Targets).as_deref(), Some("claude"));
    let (_, inner) = panel(&app, Section::Targets);
    press(&mut app, (120, 40), inner.x + 2, inner.y + 1);
    idle(&mut app);
    assert_eq!(app.panes.focus(), Focus::Panel(Section::Targets));
    assert_eq!(selected(&app, Section::Targets).as_deref(), Some("work"));
    press(&mut app, (120, 40), inner.x + 2, inner.y + 1);
    idle(&mut app);
    assert_eq!(app.panes.focus(), Focus::Main);
    assert_eq!(selected(&app, Section::Targets).as_deref(), Some("work"));
}

#[test]
fn a_click_on_a_border_focuses_its_panel() {
    let sandbox = Sandbox::new();
    let mut app = console(&sandbox);
    // At 80 by 24, Sessions is three rows high, and at 60 by 15 Secrets is its title's row.
    for (size, section) in [((80, 24), Section::Sessions), ((60, 15), Section::Secrets)] {
        app.panes.focus_panel(Section::Agents);
        drawn(&mut app, size.0, size.1);
        let (outer, _) = panel(&app, section);
        press(&mut app, size, outer.x + 1, outer.y);
        assert_eq!(app.panes.focus(), Focus::Panel(section), "{section:?}");
    }
}

#[test]
fn a_click_on_a_tab_shows_it() {
    let sandbox = Sandbox::new();
    sandbox.harness();
    let dir = sandbox.project("plain", "");
    let status = sandbox
        .pandra(&dir, &["run", "plain", "--prompt", "hi"])
        .status()
        .expect("run the agent");
    assert!(status.success(), "the run");
    let mut app = console(&sandbox);
    crate::testing::focus_panel(&mut app, Section::Sessions);
    drawn(&mut app, 120, 40);
    let tabs = app.areas().tabs;
    let main = app.areas().main.0;
    assert_eq!(tabs.len(), 2, "Details - Log");
    press(&mut app, (120, 40), tabs[1].start, main.y);
    idle(&mut app);
    assert_eq!(app.panes.tabs().1, 1);
    assert_eq!(app.panes.focus(), Focus::Panel(Section::Sessions));
}

#[test]
fn a_click_on_a_panels_tab_shows_it() {
    let sandbox = Sandbox::new();
    let mut app = console(&sandbox);
    for (tab, section) in [(1, Section::Harnesses), (0, Section::Targets)] {
        // The panels' heights follow the tab shown.
        drawn(&mut app, 120, 40);
        let tabs = app.areas().panel_tabs[3].clone();
        let (outer, _) = panel(&app, Section::Targets);
        assert_eq!(tabs.len(), 2, "Targets - Harnesses");
        press(&mut app, (120, 40), tabs[tab].start, outer.y);
        idle(&mut app);
        assert_eq!(app.panes.focus(), Focus::Panel(section), "{section:?}");
    }
}

#[test]
fn a_panels_tabs_are_pressed_only_inside_its_corners() {
    let sandbox = Sandbox::new();
    let mut app = console(&sandbox);
    // At 60 by 15, the 20 columns of Targets show `[3] Targets - Harn`, the corner at 19.
    for (column, focused) in [(19, Section::Targets), (15, Section::Harnesses)] {
        // The squashed panels move as the focus does.
        drawn(&mut app, 60, 15);
        let (outer, _) = panel(&app, Section::Targets);
        assert_eq!(outer.right(), 20);
        assert!(app.areas().panel_tabs[4].is_empty(), "Secrets has no tabs");
        press(&mut app, (60, 15), column, outer.y);
        idle(&mut app);
        assert_eq!(app.panes.focus(), Focus::Panel(focused), "{column}");
    }
}

#[test]
fn the_wheel_moves_the_selection_under_the_pointer() {
    let sandbox = Sandbox::new();
    let mut app = console(&sandbox);
    let (_, inner) = panel(&app, Section::Secrets);
    assert!(
        app.mouse(event(MouseEventKind::ScrollDown, inner.x, inner.y))
            .is_some()
    );
    idle(&mut app);
    assert_eq!(app.panes.focus(), Focus::Panel(Section::Secrets));
    assert_eq!(selected(&app, Section::Secrets).as_deref(), Some("s2"));
}

#[test]
fn the_wheel_moves_the_agent_panes_row() {
    let sandbox = Sandbox::new();
    sandbox.project("plain", "");
    let mut app = console(&sandbox);
    let _ = main_lines_at(&mut app, 80, 24);
    let main = app.areas().main.1;
    let selected = |app: &crate::app::App| app.panes.main().and_then(|pane| pane.screen.copied());
    assert!(
        selected(&app).is_some_and(|value| value.starts_with("not ready")),
        "{:?}",
        selected(&app)
    );
    assert!(
        app.mouse(event(MouseEventKind::ScrollDown, main.x + 2, main.y + 2))
            .is_some()
    );
    // One row, from the summary to the approval, as a list's selection moves.
    assert_eq!(selected(&app).as_deref(), Some("approved"));
}

#[test]
fn a_click_outside_a_pop_up_does_nothing() {
    let sandbox = Sandbox::new();
    let mut app = console(&sandbox);
    app.push(Box::new(FormScreen::new(
        "target work",
        Form::new(TargetEdit {
            name: "work".to_owned(),
            harness: pandra_protocol::HarnessKind::ClaudeCode,
            field: TargetField::Effort,
            current: None,
            sharing: Sharing::default(),
        }),
    )));
    settle(&mut app);
    let (_, inner) = panel(&app, Section::Agents);
    assert_eq!(press(&mut app, (120, 40), inner.x, inner.y + 1), None);
    assert_eq!(app.stack.len(), 1, "the form is still open");
    assert_eq!(app.panes.focus(), Focus::Panel(Section::Agents));
    let (_, inner) = panel(&app, Section::Targets);
    assert_eq!(press(&mut app, (120, 40), inner.x, inner.y + 1), None);
    assert_eq!(app.panes.focus(), Focus::Panel(Section::Agents));
    assert_eq!(selected(&app, Section::Targets).as_deref(), Some("claude"));
}

/// The row of the pop-up's line holding `text`, on a frame of 160 by 60.
fn row_of(app: &mut App, text: &str) -> u16 {
    let shown = crate::testing::lines(&drawn(app, 160, 60));
    let row = shown
        .iter()
        .position(|line| {
            line.split('┃')
                .nth(1)
                .is_some_and(|inside| inside.contains(text))
        })
        .unwrap_or_else(|| panic!("no line holds {text}: {shown:#?}"));
    u16::try_from(row).expect("a row")
}

#[test]
fn a_click_on_a_choice_selects_then_chooses_it() {
    // A form's picker.
    let sandbox = crate::testing::notifier("");
    sandbox.config(PARTS);
    let mut app = sandbox.app(Coloring::Off);
    app.push(Box::new(FormScreen::new(
        "Target",
        Form::new(TargetPicker {
            agent: Some("notifier".to_owned()),
            current: None,
        }),
    )));
    settle(&mut app);
    let row = row_of(&mut app, "work");
    let x = app.areas().popup.expect("the pop-up").1.x + 4;
    press(&mut app, (160, 60), x, row);
    assert!(
        cursor_line(&mut app).is_some_and(|line| line.contains("work")),
        "the cursor moved"
    );
    press(&mut app, (160, 60), x, row);
    wait_until(&mut app, |shown| shown.contains("config target use work"));

    // An operation's list question.
    let sandbox = crate::testing::notifier(
        "\n[mcp-servers.slack]\nurl = \"https://mcp.slack.com/mcp\"\nheaders.X-Tenant = \"{tenant}\"\n\n[mcp-servers.slack.inputs.tenant]\nrequired = true\n",
    );
    let mut app = sandbox.app(Coloring::Off);
    app.key(crate::testing::key(
        ratatui::crossterm::event::KeyCode::Char('s'),
    ));
    wait_until(&mut app, |shown| {
        shown.contains("Which values does it use?")
    });
    let first = cursor_line(&mut app).expect("a cursor");
    // The choice under the first.
    let row = row_of(&mut app, first.trim_start()) + 1;
    let x = app.areas().popup.expect("the pop-up").1.x + 4;
    press(&mut app, (160, 60), x, row);
    let second = cursor_line(&mut app).expect("a cursor");
    assert_ne!(second, first, "the cursor moved");
    press(&mut app, (160, 60), x, row);
    // Answered with the choice clicked, which the trail shows under the question.
    let answered = format!("┃ │ {}", second.trim());
    wait_until(&mut app, |shown| shown.contains(&answered));
}

#[test]
fn a_point_outside_every_area_does_nothing() {
    let sandbox = Sandbox::new();
    let mut app = console(&sandbox);
    assert_eq!(press(&mut app, (120, 40), 200, 200), None);
    assert_eq!(app.panes.focus(), Focus::Panel(Section::Agents));
}

#[test]
fn a_click_does_nothing_with_the_mouse_off() {
    let sandbox = Sandbox::new();
    let mut app = console(&sandbox);
    app.set_mouse(Mouse::Off);
    let (_, inner) = panel(&app, Section::Targets);
    assert_eq!(press(&mut app, (120, 40), inner.x, inner.y), None);
    assert_eq!(app.panes.focus(), Focus::Panel(Section::Agents));
}

#[test]
fn a_click_in_the_main_pane_focuses_it_and_selects_the_row() {
    let sandbox = Sandbox::new();
    sandbox.project("plain", "");
    let mut app = console(&sandbox);
    let main = app.areas().main.1;
    // The tree's row `Target none`, whose Enter opens the target picker, under a wrapped
    // `Status`.
    let y = main_lines_at(&mut app, 120, 40)
        .iter()
        .position(|line| line.trim_start().starts_with("Target"))
        .expect("the target's row");
    let y = main.y + u16::try_from(y).expect("a row");
    press(&mut app, (120, 40), main.x + 2, y);
    assert_eq!(app.panes.focus(), Focus::Main);
    app.key(crate::testing::key(
        ratatui::crossterm::event::KeyCode::Enter,
    ));
    settle(&mut app);
    assert_eq!(
        app.stack
            .last()
            .map(|top| top.screen.title().to_string())
            .as_deref(),
        Some("Target of plain")
    );
}

#[test]
fn a_second_click_in_the_main_pane_opens_only_a_cut_text() {
    let sandbox = Sandbox::new();
    let dir = sandbox.project("plain", "");
    std::fs::write(
        dir.join("instructions.md"),
        "First.\nSecond.\nThird.\nFourth.\n",
    )
    .expect("write the instructions");
    // The project the console runs in, which it builds again, with the instructions above.
    let mut app = crate::testing::app_in(sandbox.context_in(&dir), Coloring::Off);
    idle(&mut app);
    crate::testing::select_row(&mut app, ".");
    wait_until(&mut app, |shown| shown.contains("2 more lines"));
    let main = app.areas().main.1;
    let row = |app: &mut App, text: &str| {
        let y = main_lines_at(app, 120, 40)
            .iter()
            .position(|line| line.contains(text))
            .unwrap_or_else(|| panic!("no line holds {text}"));
        main.y + u16::try_from(y).expect("a row")
    };
    // Each row: the text of the row clicked twice, and the pop-up it opens.
    let rows = [
        ("Target", None),
        ("2 more lines", Some("Instructions of . (plain)")),
    ];
    for (text, opened) in rows {
        let y = row(&mut app, text);
        press(&mut app, (120, 40), main.x + 2, y);
        press(&mut app, (120, 40), main.x + 2, y);
        let title = app.stack.last().map(|top| top.screen.title().to_string());
        assert_eq!(title.as_deref(), opened, "{text}");
    }
}

#[test]
fn a_click_on_a_selected_key_does_what_the_key_does() {
    use ratatui::crossterm::event::KeyCode;

    let rows = [
        (
            "d",
            Outcome::Handoff(crate::HandoffCommand::DryRun {
                reference: "plain".to_owned(),
            }),
        ),
        ("q", Outcome::Quit),
    ];
    for (row, want) in rows {
        let sandbox = Sandbox::new();
        sandbox.project("plain", "");
        let mut app = console(&sandbox);
        app.key(crate::testing::key(KeyCode::Char('?')));
        let line = cursor_row(&mut app, row);
        let x = app.areas().popup.expect("the keys pop-up").1.x + 2;
        // The first press selects the row, the second is its Enter.
        assert_eq!(
            press(&mut app, (120, 40), x, line),
            Some(Outcome::Continue),
            "{row}"
        );
        assert_eq!(press(&mut app, (120, 40), x, line), Some(want), "{row}");
    }
}

/// The row of the keys pop-up's line whose key is `key`, on a frame of 120 by 40.
fn cursor_row(app: &mut App, key: &str) -> u16 {
    let shown = crate::testing::lines(&drawn(app, 120, 40));
    let row = shown
        .iter()
        .position(|line| {
            line.split('┃')
                .nth(1)
                .is_some_and(|inside| inside.split_whitespace().next() == Some(key))
        })
        .unwrap_or_else(|| panic!("no row of {key}: {shown:#?}"));
    u16::try_from(row).expect("a row")
}

/// The lines inside the pop-up of a frame of `width` by `height`.
fn popup_rows(app: &mut App, width: u16, height: u16) -> Vec<String> {
    crate::testing::popup_lines(app, width, height)
}

#[test]
fn the_wheel_scrolls_a_confirmation_by_two_lines() {
    use crate::screens::confirm::ConfirmScreen;

    let sandbox = Sandbox::new();
    sandbox.config(PARTS);
    let mut app = sandbox.app(Coloring::Off);
    let question = (1..=150)
        .map(|n| format!("line{n:03}"))
        .collect::<Vec<_>>()
        .join(" ");
    let rows: [(&str, Box<dyn crate::screen::Screen>); 1] = [(
        "a confirmation",
        Box::new(ConfirmScreen::new(
            "Stop",
            question,
            Box::new(|| crate::testing::ready("stopped")),
        )),
    )];
    for (row, screen) in rows {
        app.push(screen);
        idle(&mut app);
        let before = popup_rows(&mut app, 60, 15);
        let inner = app.areas().popup.expect("the pop-up").1;
        assert!(
            app.mouse(event(MouseEventKind::ScrollDown, inner.x + 1, inner.y + 1))
                .is_some()
        );
        let after = popup_rows(&mut app, 60, 15);
        assert_eq!(after[0], before[2], "{row}: {before:#?}\n{after:#?}");
        app.key(crate::testing::key(ratatui::crossterm::event::KeyCode::Esc));
    }
}

#[test]
fn a_click_on_the_settings_row_focuses_it_and_a_second_opens_it() {
    let sandbox = Sandbox::new();
    let mut app = console(&sandbox);
    let (_, inner) = panel(&app, Section::Settings);
    press(&mut app, (120, 40), inner.x + 2, inner.y);
    idle(&mut app);
    assert_eq!(app.panes.focus(), Focus::Panel(Section::Settings));
    press(&mut app, (120, 40), inner.x + 2, inner.y);
    idle(&mut app);
    assert_eq!(app.panes.focus(), Focus::Main);
    let (tabs, current) = app.panes.tabs();
    assert_eq!(tabs[current].name(), "Defaults");
    // The second row of the tab, `backend`.
    let (_, main) = app.areas().main;
    press(&mut app, (120, 40), main.x + 2, main.y + 1);
    idle(&mut app);
    let copied = app.panes.main().and_then(|main| main.screen.copied());
    assert_eq!(copied.as_deref(), Some("host"));
}

/// What comes between a frame and a press, given the Secrets panel's area inside its border.
type Between = fn(&mut App, Rect);

#[test]
fn a_press_is_taken_only_against_the_last_frame() {
    // Each row: what comes between the frame and the press on Targets' second row, and whether
    // the press is taken.
    let rows: [(&str, Between, bool); 7] = [
        ("nothing", |_, _| {}, true),
        (
            "a press on the bottom line, which changes nothing",
            |app, _| {
                app.mouse(event(MouseEventKind::Down(MouseButton::Left), 0, 39));
            },
            true,
        ),
        (
            "a key, then a frame",
            |app, _| {
                app.key(crate::testing::key(KeyCode::Char('z')));
                drawn(app, 120, 40);
            },
            true,
        ),
        (
            "a key",
            |app, _| {
                app.key(crate::testing::key(KeyCode::Char('z')));
            },
            false,
        ),
        ("a paste", |app, _| app.paste("z"), false),
        (
            "a wheel turn",
            |app, secrets| {
                app.mouse(event(MouseEventKind::ScrollDown, secrets.x, secrets.y));
            },
            false,
        ),
        (
            "a press",
            |app, secrets| {
                app.mouse(event(
                    MouseEventKind::Down(MouseButton::Left),
                    secrets.x,
                    secrets.y,
                ));
            },
            false,
        ),
    ];
    for (row, between, taken) in rows {
        let sandbox = Sandbox::new();
        let mut app = console(&sandbox);
        let (_, targets) = panel(&app, Section::Targets);
        let (_, secrets) = panel(&app, Section::Secrets);
        between(&mut app, secrets);
        let pressed = app.mouse(event(
            MouseEventKind::Down(MouseButton::Left),
            targets.x + 2,
            targets.y + 1,
        ));
        assert_eq!(pressed.is_some(), taken, "{row}");
        assert_eq!(
            selected(&app, Section::Targets).as_deref(),
            Some(if taken { "work" } else { "claude" }),
            "{row}"
        );
    }
}
