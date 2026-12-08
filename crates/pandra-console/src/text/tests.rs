use ratatui::text::Span;

use crate::text::{Naming, end_within, lines_within, start_within, width, wrap_words};

#[test]
fn width_counts_the_cells_each_grapheme_is_drawn_in() {
    let rows = [
        ("ascii", "abc", 3),
        // A font joins lam and alef, but a terminal gives each a cell of its own.
        ("lam alef", "لالا", 4),
        ("emoji with a skin tone", "👍🏽", 2),
        ("wide", "日本", 4),
    ];
    for (name, text, cells) in rows {
        assert_eq!(width(text), cells, "{name}");
    }
}

#[test]
fn a_cut_keeps_each_grapheme_whole() {
    assert_eq!(start_within("👍🏽", 1), "", "the start");
    assert_eq!(start_within("x👍🏽yz", 2), "x", "the start");
    assert_eq!(start_within("x👍🏽yz", 3), "x👍🏽", "the start");
    assert_eq!(end_within("ab👍🏽c", 2), "c", "the end");
    assert_eq!(end_within("ab👍🏽c", 3), "👍🏽c", "the end");
    assert_eq!(lines_within("ab👍🏽cd", 3), ["ab", "👍🏽c", "d"], "the lines");
}

#[test]
fn any_space_a_terminal_draws_is_a_place_to_break() {
    // An ideographic space, two cells wide, between two words that each fit the room.
    let lines: Vec<String> = wrap_words(
        vec![Span::raw("  Label:  ")],
        "          ",
        &[Span::raw(
            "TranscontinentalSynchronization\u{3000}DistributedReporting",
        )],
        45,
    )
    .iter()
    .map(ToString::to_string)
    .collect();
    assert_eq!(
        lines,
        [
            "  Label:  TranscontinentalSynchronization",
            "          DistributedReporting",
        ]
    );
}

#[test]
fn a_lead_that_leaves_no_room_puts_the_value_under_it() {
    let rows = [
        (
            "a lead wider than the line",
            "  MCP server a-long-name  ",
            20,
        ),
        ("a lead as wide as the line", "  MCP server ab  ", 17),
        // A wide grapheme that would pass the line's last cell.
        ("a lead a cell short of the line", "  MCP server ab  ", 18),
    ];
    for (name, lead, columns) in rows {
        let lines: Vec<String> = wrap_words(
            vec![Span::raw(lead)],
            "    ",
            &[Span::raw("\u{65e5}not allowed")],
            columns,
        )
        .iter()
        .map(ToString::to_string)
        .collect();
        assert_eq!(lines, [lead, "    \u{65e5}not allowed"], "{name}");
    }
}

/// An error with two problems and two steps, the second with a command.
fn failing(message: &str, description: &str, command: &str) -> pandra_ops::OpError {
    let issue = |message: &str| pandra_protocol::Issue {
        code: pandra_protocol::IssueCode::InputMissing,
        message: message.to_owned(),
        details: None,
    };
    let step = |description: &str, command: Option<&str>| pandra_ops::Remediation {
        command: pandra_protocol::CommandLine::new(
            command
                .into_iter()
                .flat_map(|command| command.split(' ').map(str::to_owned).collect::<Vec<_>>()),
        ),
        needs_user: false,
        description: description.to_owned(),
    };
    pandra_ops::OpError::new(pandra_protocol::ErrorCode::ConfigurationInvalid, message)
        .with_issues([issue("first problem"), issue("second problem")])
        .with_remediations([
            step("Edit the file", None),
            step(description, Some(command)),
        ])
}

/// `view`'s rows on `width` columns, as text.
fn view_rows(view: &crate::text::ErrorView, width: u16) -> Vec<String> {
    let styles = crate::style::Styles::new(crate::style::Coloring::On);
    view.rows(width, &styles)
        .iter()
        .map(ToString::to_string)
        .collect()
}

#[test]
fn an_error_view_has_its_message_problems_and_steps() {
    let view = crate::text::error_view(&failing(
        "the configuration cannot be used",
        "To set it",
        "pandra config set x y",
    ));
    assert_eq!(
        view_rows(&view, 80),
        [
            "the configuration cannot be used",
            "first problem",
            "second problem",
            "Edit the file",
            "To set it",
            "  pandra config set x y",
        ]
    );
    // A command wider than the room goes on under itself.
    let narrow = view_rows(&view, 14);
    assert_eq!(
        narrow[narrow.len() - 2..],
        ["  pandra confi", "  g set x y"]
    );
    let styles = crate::style::Styles::new(crate::style::Coloring::On);
    let message = &view.rows(80, &styles)[0];
    let style = message
        .spans
        .iter()
        .find(|span| !span.content.is_empty())
        .map(|span| message.style.patch(span.style))
        .expect("the message's text");
    assert_eq!(style.fg, Some(ratatui::style::Color::Red));
    assert!(style.add_modifier.contains(ratatui::style::Modifier::BOLD));
}

#[test]
fn an_error_views_text_stays_escaped() {
    // An operation escapes its own message; a command is shown as a shell reads it.
    let error = crate::text::error_view(&failing("bad", "To fix", "pandra run a\nb"));
    let rows = view_rows(&error, 200);
    assert_eq!(rows.len(), 6, "{rows:?}");
    assert!(
        !rows[5].contains('\n') && rows[5].contains(r"'a'$'\x0a''b'"),
        "{rows:?}"
    );
    // A warning's step comes from its details, which the operation did not escape.
    let warning = crate::text::warning_view(&pandra_protocol::Issue {
        code: pandra_protocol::IssueCode::InputMissing,
        message: "a warning".to_owned(),
        details: Some(serde_json::json!({"remediation": [
            {"description": "To fix \u{1b}[2J", "command": "pandra run a\nb"}
        ]})),
    });
    let rows = view_rows(&warning, 200);
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert!(rows.iter().all(|row| !row.contains('\u{1b}')), "{rows:?}");
}

#[test]
fn a_named_text_cuts_its_name_first() {
    let saved = || {
        Naming::new(
            "Saved: ",
            ". (/src/org/repository/notifier)",
            " is ready (r run)",
        )
    };
    let rows = [
        (
            "fits",
            saved(),
            60,
            1,
            "Saved: . (/src/org/repository/notifier) is ready (r run)",
        ),
        (
            "the name keeps its end",
            saved(),
            40,
            1,
            "Saved: . (…ry/notifier) is ready (r run)",
        ),
        (
            "the name kept at its least, then the end cut",
            saved(),
            40,
            20,
            "Saved: . (…sitory/notifier) is ready (r…",
        ),
        ("too narrow for the words", saved(), 10, 1, "Saved: … …"),
        ("plain text", Naming::from("Saved: here"), 8, 1, "Saved: …"),
    ];
    for (row, named, columns, least, want) in rows {
        assert_eq!(named.cut(columns, least), want, "{row}");
    }
}
