use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;

use crate::list::{Cut, Table, cut};
use crate::style::{Coloring, Styles};
use crate::testing::{key, lines};
use crate::text::ErrorView;
use crate::widgets::typed::Typed;

/// `table`'s lines in an area of 30 by `height`.
fn shown(table: &Table, height: u16) -> Vec<String> {
    shown_on(table, 30, height)
}

/// `table`'s lines in an area of `width` by `height`.
fn shown_on(table: &Table, width: u16, height: u16) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("a test terminal");
    let styles = Styles::new(Coloring::Off);
    terminal
        .draw(|frame| table.draw(frame, Rect::new(0, 0, width, height), &styles))
        .expect("draw");
    lines(terminal.backend().buffer())
}

#[test]
fn moving_up_a_long_list_keeps_its_view() {
    let mut table = Table::new(&["NAME"], "No rows.");
    table.set_rows((0..20).map(|row| vec![format!("row {row:02}")]).collect());
    for _ in 0..10 {
        table.handle(key(KeyCode::Down));
        shown(&table, 6);
    }
    table.handle(key(KeyCode::Up));
    assert_eq!(
        shown(&table, 6),
        ["NAME", "row 06", "row 07", "row 08", "row 09", "row 10"]
    );
}

#[test]
fn a_cut_cell_is_measured_as_the_terminal_draws_it() {
    let mut table = Table::new(&["NAME"], "No rows.");
    table.set_rows(vec![vec!["لالالالالا".to_owned()], vec!["xyz👍🏽ab".to_owned()]]);
    // A wide grapheme's second cell reads as a space.
    assert_eq!(shown_on(&table, 6, 3), ["NAME", "لالال…", "xyz👍🏽 …"]);
}

#[test]
fn page_keys_move_the_selection_a_page_and_to_the_ends() {
    let mut table = Table::new(&["NAME"], "No rows.");
    table.set_rows((0..20).map(|row| vec![format!("row {row:02}")]).collect());
    shown(&table, 6);
    let ctrl = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
    // A page is 5 rows, half a page 2.
    let rows = [
        ("PgDn", key(KeyCode::PageDown), 5),
        ("PgDn again", key(KeyCode::PageDown), 10),
        ("PgUp", key(KeyCode::PageUp), 5),
        ("Ctrl-F", ctrl('f'), 10),
        ("Ctrl-D", ctrl('d'), 12),
        ("Ctrl-U", ctrl('u'), 10),
        ("Ctrl-B", ctrl('b'), 5),
        ("End", key(KeyCode::End), 19),
        ("Home", key(KeyCode::Home), 0),
    ];
    for (row, pressed, selected) in rows {
        assert!(table.handle(pressed), "{row}");
        assert_eq!(table.selected(), Some(selected), "{row}");
    }
}

/// `table`'s lines in an area of `width` by 3, with color off.
fn panel_shown(table: &Table, width: u16) -> Vec<String> {
    shown_on(table, width, 3)
}

#[test]
fn a_panels_state_ends_at_its_edge() {
    let mut table = Table::panel("No harnesses.");
    let row = |item: &str, state: &str| vec![item.to_owned(), state.to_owned()];
    table.set_rows(vec![
        row("claude-code", "2.1.285"),
        row("codex", "not installed"),
        row("pi", "not installed"),
    ]);
    // A panel of 26 columns inside its borders.
    assert_eq!(
        panel_shown(&table, 24)[..2],
        ["claude-code      2.1.285", "codex      not installed"]
    );
    // A panel of 20: each item cut to what its own state leaves.
    assert_eq!(
        panel_shown(&table, 18),
        [
            "claude-co… 2.1.285",
            "cod… not installed",
            "pi   not installed"
        ]
    );
}

#[test]
fn a_details_table_keeps_its_columns() {
    let mut table = Table::new(&[], "No harness.");
    table.set_rows(vec![
        vec!["Version".to_owned(), "2.1.285".to_owned()],
        vec!["Source".to_owned(), "managed".to_owned()],
    ]);
    assert_eq!(
        shown_on(&table, 30, 2),
        ["Version  2.1.285", "Source   managed"]
    );
}

#[test]
fn an_empty_list_says_why() {
    let mut filtered = Table::panel("No targets.");
    filtered.set_rows(vec![vec!["work".to_owned(), "claude-code".to_owned()]]);
    for c in "/zz".chars() {
        filtered.handle(key(KeyCode::Char(c)));
    }
    filtered.handle(key(KeyCode::Enter));
    let mut empty = Table::panel("No MCP configurations.");
    empty.set_rows(Vec::new());
    let mut filtered_empty = Table::panel("No targets.");
    filtered_empty.set_rows(Vec::new());
    for c in "/work".chars() {
        filtered_empty.handle(key(KeyCode::Char(c)));
    }
    filtered_empty.handle(key(KeyCode::Enter));
    let rows = [
        ("cut at the edge", empty, 18, "No MCP configurat…"),
        ("a filter that keeps no row", filtered, 30, "No matches."),
        ("a filter over no rows", filtered_empty, 30, "No matches."),
    ];
    for (row, table, width, want) in rows {
        assert_eq!(shown_on(&table, width, 1), [want], "{row}");
    }
}

#[test]
fn clearing_a_filter_keeps_the_row_it_selected() {
    // The keys typed after `/`, and those pressed once Enter keeps the filter, if it does.
    let filtered = |typed: &str, kept: Option<&[KeyCode]>| {
        let mut table = Table::panel("No targets.");
        let row = |item: &str| vec![item.to_owned(), "claude-code".to_owned()];
        table.set_rows(vec![row("review"), row("work"), row("worker")]);
        for c in format!("/{typed}").chars() {
            table.handle(key(KeyCode::Char(c)));
        }
        if let Some(pressed) = kept {
            table.handle(key(KeyCode::Enter));
            for &code in pressed {
                table.handle(key(code));
            }
        }
        table.handle(key(KeyCode::Esc));
        table
    };
    let rows = [
        // `wor` keeps `work` and `worker`; ↓ selects `worker`, the third of all rows.
        (
            "a kept filter",
            filtered("wor", Some(&[KeyCode::Down])),
            Some(2),
        ),
        ("a filter being typed", filtered("wor", None), Some(1)),
        // A filter that keeps no row has no selection to keep.
        (
            "a filter that keeps no row",
            filtered("zz", Some(&[])),
            Some(0),
        ),
    ];
    for (row, table, selected) in rows {
        assert_eq!(table.filter().map(Typed::text), None, "{row}");
        assert_eq!(table.selected(), selected, "{row}");
    }
}

#[test]
fn the_local_projects_name_is_cut_inside_its_parentheses() {
    let mut table = Table::panel("No agents.");
    table.keep_ends(vec![0]);
    table.set_rows(vec![
        vec![
            ". (~/src/a-long-directory-name/notifier)".to_owned(),
            "ready".to_owned(),
        ],
        vec![
            "ghcr.io/acme/a-long-reference".to_owned(),
            "ready".to_owned(),
        ],
    ]);
    // The `. (` that says it is the local project stays; a reference keeps its end, as before.
    assert_eq!(
        panel_shown(&table, 30)[..2],
        [
            ". (…ctory-name/notifier) ready",
            "…o/acme/a-long-reference ready"
        ]
    );
}

#[test]
fn the_kept_rows_follow_the_filter() {
    let mut table = Table::panel("No rows.");
    assert_eq!(table.rows(), 1, "loading");
    table.set_rows(vec![
        vec!["alpha".to_owned(), "idle".to_owned()],
        vec!["beta".to_owned(), "idle".to_owned()],
        vec!["alpine".to_owned(), "active".to_owned()],
    ]);
    let rows = |table: &Table| (table.rows(), table.position());
    assert_eq!(rows(&table), (3, Some((1, 3))), "set");
    for code in [KeyCode::Char('/'), KeyCode::Char('a'), KeyCode::Char('l')] {
        table.handle(key(code));
    }
    table.handle(key(KeyCode::Enter));
    table.handle(key(KeyCode::Down));
    assert_eq!(rows(&table), (3, Some((2, 2))), "typed and kept");
    for code in [KeyCode::Char('/'), KeyCode::Char('x')] {
        table.handle(key(code));
    }
    assert_eq!(rows(&table), (3, None), "no match");
    table.handle(key(KeyCode::Backspace));
    assert_eq!(rows(&table), (3, Some((1, 2))), "a character removed");
    table.handle(key(KeyCode::Esc));
    assert_eq!(rows(&table), (3, Some((1, 3))), "cleared");
    table.handle(key(KeyCode::Char('/')));
    table.paste("bet");
    assert_eq!(rows(&table), (3, Some((1, 1))), "pasted");
    table.handle(key(KeyCode::Esc));
    table.set_rows(vec![vec!["gamma".to_owned(), "idle".to_owned()]]);
    assert_eq!(rows(&table), (1, Some((1, 1))), "new rows");
    table.set_rows(Vec::new());
    assert_eq!(rows(&table), (1, None), "no rows keeps its line");
}

#[test]
fn a_cut_follows_its_column() {
    let rows = [
        (
            "message",
            "vm guest missing beside /Users/me/bin/pandra",
            20,
            Cut::KeepStart,
            "vm guest missing be…",
        ),
        (
            "reference",
            "ghcr.io/acme/reviewer",
            12,
            Cut::KeepEnd,
            "…me/reviewer",
        ),
        (
            "local",
            ". (/home/me/src/notifier)",
            14,
            Cut::KeepEnd,
            ". (…/notifier)",
        ),
        ("fits", "work", 8, Cut::KeepEnd, "work"),
    ];
    for (row, text, width, at, want) in rows {
        assert_eq!(cut(text, width, at), want, "{row}");
    }
}

#[test]
fn a_link_s_underline_ends_with_its_text() {
    use ratatui::style::Modifier;

    let mut table = Table::new(&[], "No rows.");
    table.set_rows(vec![
        vec!["Target".to_owned(), "work".to_owned()],
        vec!["Backend".to_owned(), "local".to_owned()],
    ]);
    table.set_links(vec![true, false]);
    for coloring in [Coloring::On, Coloring::Off] {
        let mut terminal = Terminal::new(TestBackend::new(30, 2)).expect("a test terminal");
        let styles = Styles::new(coloring);
        terminal
            .draw(|frame| table.draw(frame, Rect::new(0, 0, 30, 2), &styles))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        let underlined = |x: u16, y: u16| buffer[(x, y)].modifier.contains(Modifier::UNDERLINED);
        // The value column starts after the widest label, `Backend`, and two columns.
        let rows = [
            ("the link's label", 0, 0..6, false),
            ("the link's value", 0, 9..13, true),
            ("the blank after the link's value", 0, 13..14, false),
            ("another row's label", 1, 0..7, false),
            ("another row's value", 1, 9..14, false),
        ];
        for (row, y, columns, want) in rows {
            for x in columns {
                assert_eq!(underlined(x, y), want, "{coloring:?}, {row}, column {x}");
            }
        }
    }
}

/// The bottom line says a panel's warnings when they change, not on every load.
#[test]
fn warnings_are_said_once_when_they_change() {
    let mut warnings = super::Warnings::default();
    let one = || vec![ErrorView::notice("a record cannot be used")];
    warnings.set(one());
    let said = warnings.said().map(|said| said.message);
    warnings.set(one());
    let again = warnings.said().map(|said| said.message);
    warnings.set(Vec::new());
    let cleared = warnings.said().map(|said| said.message);
    assert_eq!(
        (said.as_deref(), again, cleared),
        (Some("1 warning: w shows it"), None, None)
    );
}

#[test]
fn a_tall_wrapped_row_scrolls_to_its_last_line() {
    let mut table = Table::new(&[], "No rows.");
    table.numbered();
    table.wrapped();
    table.set_rows(vec![
        vec!["one two three four five six seven eight nine ten END".to_owned()],
        vec!["short".to_owned()],
    ]);
    // The first row takes three lines of 30 columns, one more than the table's two.
    assert_eq!(
        shown(&table, 2),
        [
            "› 1. one two three four five",
            "     six seven eight nine ten"
        ]
    );
    table.handle(key(KeyCode::Down));
    assert_eq!(
        (shown(&table, 2), table.selected()),
        (
            vec![
                "     six seven eight nine ten".to_owned(),
                "     END".to_owned()
            ],
            Some(0)
        )
    );
    // A line of the scrolled row is that row's, and Down at its last line moves on.
    assert_eq!(table.row_at(0, 1), Some(0));
    table.handle(key(KeyCode::Down));
    assert_eq!(shown(&table, 2), ["     END", "› 2. short"]);
}

#[test]
fn a_scrolled_row_keeps_its_place() {
    let rows = vec![vec![
        "one two three four five six seven eight nine ten eleven twelve END".to_owned(),
    ]];
    let mut table = Table::new(&[], "No rows.");
    table.wrapped();
    table.set_rows(rows.clone());
    shown(&table, 2);
    table.handle(key(KeyCode::Down));
    let end = ["seven eight nine ten eleven", "twelve END"];
    assert_eq!(shown(&table, 2), end);
    // Down at the last line of the last row moves nothing.
    table.handle(key(KeyCode::Down));
    assert_eq!(shown(&table, 2), end, "after Down at the end");
    // The same rows loaded again leave the row where it was.
    table.set_rows(rows);
    assert_eq!(shown(&table, 2), end, "after the same rows again");
}

#[test]
fn a_panel_filter_is_edited_at_the_cursor() {
    let ctrl_u = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL);
    let rows: [(&str, Vec<KeyEvent>, &str); 2] = [
        (
            "insert in the middle",
            vec![
                key(KeyCode::Char('n')),
                key(KeyCode::Char('t')),
                key(KeyCode::Char('e')),
                key(KeyCode::Char('s')),
                key(KeyCode::Home),
                key(KeyCode::Right),
                key(KeyCode::Char('o')),
            ],
            "notes",
        ),
        (
            "ctrl-u clears",
            vec![key(KeyCode::Char('a')), key(KeyCode::Char('b')), ctrl_u],
            "",
        ),
    ];
    for (row, keys, want) in rows {
        let mut table = Table::panel("No agents.");
        table.set_rows(vec![vec!["notes".to_owned(), "ready".to_owned()]]);
        table.handle(key(KeyCode::Char('/')));
        for key in keys {
            table.handle(key);
        }
        assert_eq!(table.filter().map(Typed::text), Some(want), "{row}");
    }
}

#[test]
fn a_wrapped_row_goes_on_under_its_column() {
    let mut table = Table::new(&[], "No rows.");
    table.wrapped_under(10);
    // Two spaces where the value meets the table's edge, which the value keeps.
    table.set_rows(vec![vec![
        "label".to_owned(),
        "abcdefghijklmnopqrstuvwxyzABCD  tail".to_owned(),
    ]]);
    // At 16 columns, half the width, 8, is less than the column.
    let rows: [(&str, u16, &[&str]); 2] = [
        (
            "column",
            40,
            &[
                "label     abcdefghijklmnopqrstuvwxyzABCD",
                "            tail",
            ],
        ),
        (
            "half_width",
            16,
            &[
                "label   abcdefgh",
                "        ijklmnop",
                "        qrstuvwx",
                "        yzABCD",
                "        tail",
            ],
        ),
    ];
    for (row, width, expected) in rows {
        let shown: Vec<String> = shown_on(&table, width, 8)
            .iter()
            .map(|line| line.trim_end().to_owned())
            .filter(|line| !line.is_empty())
            .collect();
        assert_eq!(shown, expected, "{row}");
    }
}

#[test]
fn a_wrapped_links_underline_is_on_its_value() {
    use ratatui::style::Modifier;

    let mut table = Table::new(&[], "No rows.");
    table.wrapped_under(10);
    table.set_rows(vec![
        vec!["target".to_owned(), "work".to_owned()],
        vec!["backend".to_owned(), "vm".to_owned()],
    ]);
    table.set_links(vec![true, false]);
    for coloring in [Coloring::On, Coloring::Off] {
        let mut terminal = Terminal::new(TestBackend::new(30, 2)).expect("a test terminal");
        let styles = Styles::new(coloring);
        terminal
            .draw(|frame| table.draw(frame, Rect::new(0, 0, 30, 2), &styles))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        let underlined = |x: u16, y: u16| buffer[(x, y)].modifier.contains(Modifier::UNDERLINED);
        let rows = [
            ("the link's label", 0, 0..6, false),
            ("the spaces after the link's label", 0, 6..10, false),
            ("the link's value", 0, 10..14, true),
            ("the blank after the link's value", 0, 14..15, false),
            ("another row", 1, 0..12, false),
        ];
        for (row, y, columns, want) in rows {
            for x in columns {
                assert_eq!(underlined(x, y), want, "{coloring:?}, {row}, column {x}");
            }
        }
    }
}
