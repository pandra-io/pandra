//! The zones of a question pop-up: a fix's checklist, the header, and the trail, which rows give
//! way on a short terminal, Page Up and Page Down, and the place a sequence keeps.

use std::sync::Arc;

use pandra_ops::{
    AllowanceView, Answer, ConfirmDefault, Framing, PartFraming, Question, Row, RowLabel,
    ServerRows, TextCheck,
};
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::Rect;

use super::framing::{SOURCES, brave_search, framed, server, trail_rows};
use super::{Asked, Reply, drawn, lines, list, popup, text_field, typed};
use crate::style::Coloring;
use crate::testing::key;
use crate::widgets::question::zones::{Checklist, ChecklistRow, Follow, Mark};
use crate::widgets::question::{Escape, QuestionBox, QuestionView};

/// A checklist row labeled `label`, marked `mark`, about `follow`.
fn row(label: &str, mark: Mark, follow: Follow) -> ChecklistRow {
    ChecklistRow {
        label: label.to_owned(),
        why: "not allowed".to_owned(),
        mark,
        follow,
    }
}

/// The part `label` named `name`, about the server `server`, with `rows` rows.
fn part(label: &str, name: &str, server: Option<&str>, rows: usize) -> Arc<PartFraming> {
    Arc::new(PartFraming {
        label: label.to_owned(),
        name: name.to_owned(),
        of: None,
        details: Vec::new(),
        rows: (0..rows)
            .map(|row| Row::one(RowLabel::Args, format!("row {row:02}")))
            .collect(),
        server: server.map(str::to_owned),
    })
}

/// The mark each of `rows` starts with: its first two characters.
fn marks_of(rows: &[String]) -> Vec<String> {
    rows.iter()
        .map(|row| row.chars().take(2).collect())
        .collect()
}

/// A question of the sequence that `the_current_row_follows_the_question` walks: what it is,
/// its part, its item and hint, and the mark each row of the checklist then has.
type Step<'a> = (
    &'a str,
    Option<&'a Arc<PartFraming>>,
    Option<(&'a str, &'a str)>,
    [&'a str; 4],
);

/// A box asking which of [`SOURCES`] gives `BRAVE_API_KEY`'s value, its first question answered,
/// with the cursor on row `cursor`, and `checklist` on top.
fn walk_at_source(checklist: Option<Checklist>, cursor: usize) -> QuestionBox {
    let part = brave_search();
    let item = Some(("BRAVE_API_KEY", "Your Brave Search API key · required"));
    let mut questions = QuestionBox::default();
    questions.set_checklist(checklist);
    questions.ask(framed(
        list("How?", &["Use a saved secret", "Give its source"]),
        &part,
        item,
        "How do you want to provide it?",
    ));
    questions.handle(key(KeyCode::Down));
    questions.handle(key(KeyCode::Enter));
    questions.ask(framed(
        list("Where?", &SOURCES),
        &part,
        item,
        "Where is the value?",
    ));
    for _ in 0..cursor {
        questions.handle(key(KeyCode::Down));
    }
    questions
}

#[test]
fn a_sequence_keeps_its_place() {
    let tall: Vec<String> = (0..12).map(|row| format!("row {row:02}")).collect();
    let tall: Vec<&str> = tall.iter().map(String::as_str).collect();
    let mut questions = QuestionBox::default();
    questions.ask(QuestionView::new(list("Which?", &tall), Escape::GoesBack));
    let (first, _) = popup(&questions, (80, 40));
    questions.handle(key(KeyCode::Enter));
    questions.ask(QuestionView::new(
        list("And?", &["one", "two"]),
        Escape::GoesBack,
    ));
    let (second, _) = popup(&questions, (80, 40));
    assert_eq!(second, first);

    questions.clear();
    questions.ask(QuestionView::new(
        list("And?", &["one", "two"]),
        Escape::GoesBack,
    ));
    let (after, _) = popup(&questions, (80, 40));
    assert!(after.height < first.height, "{after:?} after {first:?}");
    // A resize places it afresh, in the middle: a question of two rows, six with its border.
    let (resized, _) = popup(&questions, (100, 50));
    assert_eq!(resized, Rect::new(10, 22, 80, 6));
    // A sequence that starts short grows down, its top row kept.
    let mut growing = QuestionBox::default();
    growing.ask(QuestionView::new(
        list("And?", &["one", "two"]),
        Escape::GoesBack,
    ));
    let (short, _) = popup(&growing, (80, 40));
    growing.handle(key(KeyCode::Enter));
    growing.ask(QuestionView::new(list("Which?", &tall), Escape::GoesBack));
    let (grown, _) = popup(&growing, (80, 40));
    assert_eq!((grown.y, grown.height > short.height), (short.y, true));
}

#[test]
fn a_wide_label_leaves_the_reasons_in_sight() {
    let checklist = Checklist::new(vec![
        row(
            &format!("MCP server {}", "b".repeat(48)),
            Mark::Waiting,
            Follow::Server("brave-search".to_owned()),
        ),
        ChecklistRow {
            label: "Approval".to_owned(),
            why: "needs approval".to_owned(),
            mark: Mark::Done,
            follow: Follow::Nothing,
        },
    ]);
    let questions = walk_at_source(Some(checklist), 0);
    // 54 columns inside the pop-up: the labels' column takes half of the 52 after the mark.
    let (_, rows) = popup(&questions, (60, 24));
    assert_eq!(
        rows[..2],
        [
            "→ MCP server bbbbbbbbbbbbbb…  not allowed",
            "✓ Approval                    needs approval",
        ]
    );
}

#[test]
fn a_long_row_keeps_its_mark_and_its_start() {
    let checklist = Checklist::new(vec![ChecklistRow {
        label: format!(
            "MCP server \"brave-search\" of . (/home/{}/notifier): value of `region` is `..`",
            "u".repeat(40)
        ),
        why: String::new(),
        mark: Mark::Waiting,
        follow: Follow::Server("brave-search".to_owned()),
    }]);
    let questions = walk_at_source(Some(checklist), 0);
    // 74 columns inside the pop-up: the mark, then 71 columns of the row's start and `…`.
    let (_, rows) = popup(&questions, (80, 24));
    assert_eq!(
        rows[0],
        "→ MCP server \"brave-search\" of . (/home/uuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuu…"
    );
}

#[test]
fn the_current_row_follows_the_question() {
    let follows = |name: &str| Follow::Server(name.to_owned());
    let mut questions = QuestionBox::default();
    questions.set_checklist(Some(Checklist::new(vec![
        row("Approval", Mark::Done, Follow::Nothing),
        row("MCP server slack", Mark::Waiting, follows("slack")),
        row("MCP server time", Mark::Waiting, follows("time")),
        row(
            "Variable CHANNEL",
            Mark::Waiting,
            Follow::Variable("CHANNEL".to_owned()),
        ),
    ])));
    let slack = part("MCP server", "slack", Some("slack"), 1);
    let time = part("MCP server", "time (npx)", Some("time"), 1);
    let login = part("Login", "anthropic api-key (ANTHROPIC_API_KEY)", None, 0);
    let steps: [Step<'_>; 5] = [
        (
            "an input of slack",
            Some(&slack),
            Some(("token", "Slack bot token")),
            ["✓ ", "→ ", "  ", "  "],
        ),
        ("time", Some(&time), None, ["✓ ", "  ", "→ ", "  "]),
        (
            "slack's allowance",
            Some(&slack),
            None,
            ["✓ ", "→ ", "  ", "  "],
        ),
        (
            "a variable",
            None,
            Some(("CHANNEL", "channel to post to")),
            ["✓ ", "  ", "  ", "→ "],
        ),
        (
            "a part of no server",
            Some(&login),
            None,
            ["✓ ", "  ", "  ", "→ "],
        ),
    ];
    for (step, part, item, marks) in steps {
        let view = QuestionView::new(list("Q", &["one"]), Escape::GoesBack).framed(Some(
            pandra_ops::Framing {
                part: part.cloned(),
                item: item.map(|(name, hint)| pandra_ops::ItemFraming {
                    kind: pandra_ops::ItemKind::Input,
                    name: name.to_owned(),
                    hint: Some(hint.to_owned()),
                    key: name.to_owned(),
                }),
                question: "Q".to_owned(),
                refused: None,
                allowance: None,
                placeholder: None,
            },
        ));
        questions.ask(view);
        let (_, rows) = popup(&questions, (80, 40));
        assert_eq!(marks_of(&rows[..4]), marks, "{step}: {rows:#?}");
        questions.handle(key(KeyCode::Enter));
    }

    // Two servers whose names share their first 200 characters, which an escaped name keeps.
    let shared = "s".repeat(200);
    let (first, second) = (format!("{shared}a"), format!("{shared}b"));
    let mut questions = QuestionBox::default();
    questions.set_checklist(Some(Checklist::new(vec![
        row("MCP server first", Mark::Waiting, follows(&first)),
        row("MCP server second", Mark::Waiting, follows(&second)),
    ])));
    let name = crate::text::cell(&second);
    questions.ask(framed(
        list("Q", &["one"]),
        &part("MCP server", &name, Some(&second), 1),
        None,
        "Q",
    ));
    let (_, rows) = popup(&questions, (80, 40));
    assert_eq!(marks_of(&rows[..2]), ["  ", "→ "], "{rows:#?}");
}

#[test]
fn every_row_about_the_server_follows_it() {
    let slack = Follow::Server("slack".to_owned());
    let mut questions = QuestionBox::default();
    questions.set_checklist(Some(Checklist::new(vec![
        ChecklistRow {
            why: "missing: token".to_owned(),
            ..row("MCP server slack", Mark::Waiting, slack.clone())
        },
        ChecklistRow {
            label: "MCP server \"slack\" of notifier: value of `region` is `..`".to_owned(),
            why: String::new(),
            mark: Mark::Waiting,
            follow: slack,
        },
        row(
            "MCP server time",
            Mark::Waiting,
            Follow::Server("time".to_owned()),
        ),
    ])));
    let which = |name: &str| framed(list("Q", &["one"]), &server(name, 1, &[]), None, "Q");

    questions.ask(which("slack"));
    let (_, rows) = popup(&questions, (80, 40));
    assert_eq!(marks_of(&rows[..3]), ["→ ", "→ ", "  "], "{rows:#?}");
    questions.handle(key(KeyCode::Enter));
    questions.ask(which("time"));
    let (_, rows) = popup(&questions, (80, 40));
    assert_eq!(marks_of(&rows[..3]), ["  ", "  ", "→ "], "{rows:#?}");
}

#[test]
fn the_fix_draws_its_checklist_above_the_header() {
    let mut questions = QuestionBox::default();
    questions.set_checklist(Some(Checklist::new(vec![
        ChecklistRow {
            why: "missing: BRAVE_API_KEY".to_owned(),
            ..row(
                "MCP server brave-search",
                Mark::Waiting,
                Follow::Server("brave-search".to_owned()),
            )
        },
        row(
            "MCP server time",
            Mark::Waiting,
            Follow::Server("time".to_owned()),
        ),
    ])));
    let part = brave_search();
    questions.ask(framed(
        list("Which?", &["Use a saved secret", "New values"]),
        &part,
        None,
        "Which values does it use?",
    ));
    questions.handle(key(KeyCode::Down));
    questions.handle(key(KeyCode::Enter));
    questions.ask(framed(
        list(
            "How?",
            &[
                "Use a saved secret",
                "Type or paste the value",
                "Give its source",
            ],
        ),
        &part,
        Some((
            "BRAVE_API_KEY",
            "Your Brave Search API key · required · secret",
        )),
        "How do you want to provide it?",
    ));

    let (_, _, rows) = trail_rows(&questions, Coloring::On, (82, 40));
    assert_eq!(
        rows,
        [
            "→ MCP server brave-search  missing: BRAVE_API_KEY",
            "  MCP server time          not allowed",
            "RULE",
            "MCP server  brave-search  1 of 2  io.github.brave/brave-search-mcp-server 2…",
            "Input       BRAVE_API_KEY  Your Brave Search API key · required · secret",
            "RULE",
            "◇ Which values does it use?",
            "│ New values",
            "◆ How do you want to provide it?",
            "│ › 1. Use a saved secret",
            "│   2. Type or paste the value",
            "│   3. Give its source",
            "└",
        ]
    );
}

#[test]
fn the_oldest_steps_fold() {
    let part = brave_search();
    let item = Some(("api_key", "the hint"));
    let mut questions = QuestionBox::default();
    questions.ask(framed(
        list("Which?", &["New values"]),
        &part,
        None,
        "Which values does it use?",
    ));
    questions.handle(key(KeyCode::Enter));
    // A hidden value, whose answer the fold must not show.
    questions.ask(
        QuestionView::new(Asked::Secret("Value".to_owned()), Escape::GoesBack).framed(Some(
            Framing {
                part: Some(Arc::clone(&part)),
                item: None,
                question: "Value".to_owned(),
                refused: None,
                allowance: None,
                placeholder: None,
            },
        )),
    );
    typed(&mut questions, "s3cret");
    questions.handle(key(KeyCode::Enter));
    questions.ask(framed(
        list("Where?", &["Command"]),
        &part,
        item,
        "Where is the value?",
    ));
    questions.handle(key(KeyCode::Enter));
    questions.ask(framed(
        text_field("Command", TextCheck::Any),
        &part,
        item,
        "Command",
    ));
    typed(&mut questions, "printf a");
    questions.handle(key(KeyCode::Enter));
    questions.ask(framed(
        text_field("Name", TextCheck::Any),
        &part,
        item,
        "Secret name",
    ));
    typed(&mut questions, "tok");
    questions.handle(key(KeyCode::Enter));
    questions.ask(framed(
        list("How?", &SOURCES),
        &part,
        item,
        "How is it sent?",
    ));

    // Sixteen rows: the header and its rule, then the trail, whose question takes eight.
    let rows = lines(&drawn(&questions, (80, 24), Rect::new(0, 0, 76, 16)));
    assert_eq!(
        rows[3..9],
        [
            "◇ 3 answers  New values · ******** · Command",
            "◇ Command",
            "│ printf a",
            "◇ Secret name",
            "│ tok",
            "◆ How is it sent?",
        ],
        "{rows:#?}"
    );
    assert_eq!(rows[15], "└", "{rows:#?}");
}

#[test]
fn a_long_list_pages_under_its_question() {
    let thirty: Vec<String> = (1..=30).map(|row| format!("r{row}")).collect();
    let thirty: Vec<&str> = thirty.iter().map(String::as_str).collect();
    let mut questions = QuestionBox::default();
    questions.ask(QuestionView::new(list("Which?", &thirty), Escape::GoesBack));

    // The pop-up grows to the row above the bottom line: 18 rows inside, 16 of them the list's.
    let (first, rows) = popup(&questions, (80, 24));
    assert_eq!(
        (rows[0].as_str(), rows[1].as_str(), rows[16].as_str()),
        ("◆ Which?", "> ›  1. r1", "│   16. r16")
    );
    assert!(
        questions
            .keys()
            .iter()
            .any(|hint| (hint.key, hint.label) == ("pgup/pgdn", "page"))
    );
    questions.handle(key(KeyCode::PageDown));
    let (area, rows) = popup(&questions, (80, 24));
    assert_eq!(area, first);
    assert_eq!(rows[0], "◆ Which?");
    assert!(rows.contains(&"> › 17. r17".to_owned()), "{rows:#?}");
    questions.handle(key(KeyCode::PageUp));
    let (_, rows) = popup(&questions, (80, 24));
    assert_eq!(rows[1], "> ›  1. r1");
}

/// `Allow it?`, whose default is yes, about what `rows` shows.
fn allow_it(rows: ServerRows) -> QuestionView {
    let asked = Asked::Question(Question::Confirm {
        message: "Allow it?".to_owned(),
        default: ConfirmDefault::Yes,
    });
    QuestionView::new(asked, Escape::GoesBack).framed(Some(Framing {
        part: None,
        item: None,
        question: "Allow it?".to_owned(),
        refused: None,
        allowance: Some(AllowanceView {
            server: "time".to_owned(),
            agent: "notifier".to_owned(),
            rows,
            replaces: None,
        }),
        placeholder: None,
    }))
}

/// A server's rows of `inputs` input rows, and no destination.
fn input_rows(inputs: usize) -> ServerRows {
    ServerRows {
        lead: Vec::new(),
        identity: "io.github.example/time 1.0.0".to_owned(),
        registry: None,
        check: None,
        destination: None,
        extra: vec![Row {
            label: RowLabel::Inputs,
            items: (1..=inputs).map(|input| format!("in{input:02}")).collect(),
        }],
    }
}

#[test]
fn a_question_without_a_list_scrolls_what_it_shows() {
    let scrolls = |questions: &QuestionBox| {
        questions
            .keys()
            .iter()
            .any(|hint| (hint.key, hint.label) == ("pgup/pgdn", "scroll"))
    };
    // The heading, the `Server` row, and 29 inputs, of which 15 rows show at first.
    let mut questions = QuestionBox::default();
    questions.ask(allow_it(input_rows(29)));
    let (_, top) = popup(&questions, (80, 24));
    assert_eq!(
        (top[0].as_str(), top[15].as_str(), top[16].as_str()),
        (
            "◆ Allow it?",
            "│           in13",
            "│ ○ Allow    ● Don't allow"
        )
    );
    assert!(scrolls(&questions));
    questions.handle(key(KeyCode::PageDown));
    let (_, rows) = popup(&questions, (80, 24));
    assert_eq!(
        (rows[0].as_str(), rows[1].as_str(), rows[16].as_str()),
        (
            "◆ Allow it?",
            "│           in14",
            "│ ○ Allow    ● Don't allow"
        )
    );
    // PgUp scrolls back to the top.
    questions.handle(key(KeyCode::PageUp));
    assert_eq!(popup(&questions, (80, 24)).1, top);

    let mut questions = QuestionBox::default();
    questions.ask(allow_it(input_rows(1)));
    popup(&questions, (80, 24));
    assert!(!scrolls(&questions));
}

#[test]
fn a_small_terminal_keeps_the_question_and_its_row() {
    // What shows inside the pop-up, its empty rows left out.
    let kept = |questions: &QuestionBox, size: (u16, u16)| -> Vec<String> {
        let (_, rows) = popup(questions, size);
        rows.into_iter().filter(|row| !row.is_empty()).collect()
    };
    let checklist = || {
        Checklist::new(vec![row(
            "MCP server brave-search",
            Mark::Waiting,
            Follow::Server("brave-search".to_owned()),
        )])
    };
    let mut walk = walk_at_source(Some(checklist()), 0);
    walk.handle(key(KeyCode::Down));
    walk.handle(key(KeyCode::Down));
    assert_eq!(
        kept(&walk, (82, 23)),
        ["◆ Where is the value?", "> › 3. AWS Secrets Manager ARN"],
        "below 24 rows"
    );
    assert_eq!(
        kept(&walk, (82, 24))[..5],
        [
            "→ MCP server brave-search  not allowed",
            "RULE",
            "MCP server  brave-search  1 of 2  io.github.brave/brave-search-mcp-server 2…",
            "Input       BRAVE_API_KEY  Your Brave Search API key · required",
            "RULE",
        ],
        "at 24 rows"
    );

    let mut field = QuestionBox::default();
    field.ask(QuestionView::new(
        text_field("Name", TextCheck::VariableName),
        Escape::GoesBack,
    ));
    typed(&mut field, "1abc");
    field.handle(key(KeyCode::Enter));
    assert_eq!(
        kept(&field, (80, 20)),
        ["◆ Name  required", "│ › 1abc", "│ with a digit"],
        "a refused field"
    );

    // The heading and five rows, one of which shows at a time.
    let mut allow = QuestionBox::default();
    allow.ask(allow_it(ServerRows {
        registry: Some("MCP Registry, registry.example".to_owned()),
        destination: Some(pandra_ops::Destination {
            place: pandra_protocol::McpDestination {
                kind: pandra_protocol::McpDestinationKind::Local,
                url: None,
                origin: None,
                command: Some(["uvx", "mcp-server-time"].map(str::to_owned).to_vec()),
            },
            method: "pypi:mcp-server-time".to_owned(),
            supported: true,
        }),
        ..input_rows(1)
    }));
    let mut seen = Vec::new();
    for _ in 0..6 {
        let rows = kept(&allow, (80, 23));
        assert_eq!(
            (rows.len(), rows[0].as_str(), rows[2].as_str()),
            (3, "◆ Allow it?", "│ ○ Allow    ● Don't allow"),
            "{rows:#?}"
        );
        seen.push(rows[1].clone());
        allow.handle(key(KeyCode::PageDown));
    }
    assert_eq!(
        seen,
        [
            "│ MCP server \"time\" of notifier would receive:",
            "│   Server    io.github.example/time 1.0.0",
            "│   Registry  MCP Registry, registry.example",
            "│   Command   uvx",
            "│   Args      mcp-server-time",
            "│   Inputs    in01",
        ]
    );
    assert!(allow.handle(key(KeyCode::Char('y'))).is_none());
    assert!(matches!(
        allow.handle(key(KeyCode::Enter)),
        Some(Reply::Answer(Answer::Yes))
    ));
}

#[test]
fn the_for_row_is_cut_at_the_width() {
    let opener = format!("MCP configuration {}", "x".repeat(102));
    let mut questions = QuestionBox::default();
    questions.set_opener(Some(opener));
    questions.ask(QuestionView::new(
        text_field("Secret name", TextCheck::Any),
        Escape::GoesBack,
    ));
    let (inner, _, rows) = trail_rows(&questions, Coloring::Off, (40, 30));
    let width = usize::from(inner.width);
    assert!(
        rows[0].starts_with("For  MCP configuration x") && rows[0].ends_with('…'),
        "{rows:#?}"
    );
    assert_eq!(rows[0].chars().count(), width, "{rows:#?}");
    assert_eq!(rows[1..3], ["RULE", "◆ Secret name  optional"], "{rows:#?}");
}
