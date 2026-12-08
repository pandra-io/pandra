//! The save pop-up an agent's change opens: a diff of the parts, its rows colored and its headings
//! kept to one row.

use pandra_ops::{ConfigChange, PartKind, Scope, SetRequest, SetValue};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::KeyCode;
use ratatui::style::{Color, Modifier};

use super::{SLACK, to_row};
use crate::screens::save::SaveScreen;
use crate::style::Coloring;
use crate::testing::{
    Sandbox, changes_heading, drawn, key, lines, notifier, popup_lines, wait_until,
};

#[test]
fn the_save_pop_up_is_a_diff() {
    let config = "[secrets.tok]\nenv = \"TOK\"\n\n[mcp.own]\ninputs.token = { secret = \"tok\" }\ninputs.tenant = \"T2\"\n\n[agents.notifier]\nmcp.slack = \"own\"\n\n[allowed-servers.notifier.slack]\ninputs = { tenant = { value = \"T2\" }, token = { secret = \"tok\" } }\nurl = \"https://mcp.slack.com/mcp\"\n";
    let removed = "- MCP server slack  uses own, allowed";
    for (coloring, red) in [(Coloring::On, Color::Red), (Coloring::Off, Color::Reset)] {
        let sandbox = notifier(SLACK);
        sandbox.config(config);
        let mut app = sandbox.app(coloring);
        to_row(&mut app, "Configuration");
        app.key(key(KeyCode::Char('U')));
        wait_until(&mut app, |shown| shown.contains(removed));
        let buffer = drawn(&mut app, 160, 60);
        assert!(
            style_at(&buffer, "Agent notifier", "Agent").1,
            "{coloring:?}"
        );
        assert_eq!(
            style_at(&buffer, removed, "-"),
            (red, false),
            "{coloring:?}"
        );
    }

    // A changed field's two rows, each colored whole: the mark, the field, and the value.
    for (coloring, red, green) in [
        (Coloring::On, Color::Red, Color::Green),
        (Coloring::Off, Color::Reset, Color::Reset),
    ] {
        let sandbox = Sandbox::new();
        sandbox.config("[mcp.own]\ninputs.tenant = \"T2\"\n");
        let mut app = sandbox.app(coloring);
        app.push(Box::new(SaveScreen::new("Set", || {
            vec![set("mcp.own.inputs.tenant", "T3")]
        })));
        let (old, new) = ("- tenant  \"T2\"", "+ tenant  \"T3\"");
        wait_until(&mut app, |shown| shown.contains(new));
        let buffer = drawn(&mut app, 160, 60);
        for (row, mark, color) in [(old, "-", red), (new, "+", green)] {
            for at in [mark, "tenant", "\"T"] {
                assert_eq!(
                    style_at(&buffer, row, at),
                    (color, false),
                    "{coloring:?} {row} at {at}"
                );
            }
        }
    }

    // An agent whose reference is wider than the pop-up keeps the end of its name on one row.
    let sandbox = Sandbox::new();
    let file = sandbox.config("");
    let mut app = sandbox.app(Coloring::Off);
    app.push(Box::new(SaveScreen::new("Set", || {
        vec![set(
            "agents.\"ghcr.io/acme/a-very-long-organization/research-assistant\".env.REGION",
            "eu",
        )]
    })));
    wait_until(&mut app, |shown| shown.contains("pandra config"));

    // The console's narrowest screen, which the heading is wider than.
    let rows = popup_lines(&mut app, 60, 40);

    let changes = changes_heading(&rows, &file).end;
    let heading = &rows[changes];
    assert!(
        heading.starts_with("  Agent …") && heading.ends_with("research-assistant"),
        "{rows:#?}"
    );
    assert_eq!(
        rows[changes + 1],
        "  + variable REGION  \"eu\"",
        "{rows:#?}"
    );
}

#[test]
fn a_copy_heading_keeps_its_mark_when_cut() {
    let source = "a-very-long-source-target-for-the-work-of-acme";
    let sandbox = Sandbox::new();
    let file = sandbox.config(&format!("[targets.{source}]\nharness = \"claude-code\"\n"));
    let mut app = sandbox.app(Coloring::Off);
    app.push(Box::new(SaveScreen::new("Copy", move || {
        vec![ConfigChange::Copy {
            part: PartKind::Target,
            from: source.to_owned(),
            to: "work-2".to_owned(),
        }]
    })));
    wait_until(&mut app, |shown| shown.contains("pandra config"));

    // The console's narrowest screen, which the heading is wider than.
    let rows = popup_lines(&mut app, 60, 40);

    let heading = &rows[changes_heading(&rows, &file).end];
    assert!(
        heading.starts_with("  Target work-2 (copy of …") && heading.ends_with("-of-acme)"),
        "{rows:#?}"
    );
}

/// `config set KEY VALUE` from the root.
fn set(key: &str, value: &str) -> ConfigChange {
    ConfigChange::Set(SetRequest {
        scope: Scope::Root,
        key: key.to_owned(),
        value: SetValue::Text(value.to_owned()),
    })
}

/// The color and the boldness of the cell where `at` starts, in the first row that holds `row`.
fn style_at(buffer: &Buffer, row: &str, at: &str) -> (Color, bool) {
    let shown = lines(buffer);
    let (y, line) = shown
        .iter()
        .enumerate()
        .find(|(_, line)| line.contains(row))
        .unwrap_or_else(|| panic!("no row {row}: {shown:#?}"));
    let start = line.find(row).expect("the row") + row.find(at).expect("the text in the row");
    let x = line[..start].chars().count();
    let cell = &buffer[(
        u16::try_from(x).expect("a column"),
        u16::try_from(y).expect("a row"),
    )];
    (cell.fg, cell.modifier.contains(Modifier::BOLD))
}
