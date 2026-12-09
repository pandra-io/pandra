//! A framed question drawn as a trail: the header of its part and item, the answered steps, and
//! the question asked now in its gutter, and the bar on a list's selected row.

use std::sync::Arc;

use pandra_ops::{
    AllowanceView, ConfirmDefault, Destination, Framing, ItemFraming, ItemKind, PartFraming,
    Question, Row, RowLabel, ServerRows,
};
use pandra_protocol::{McpDestination, McpDestinationKind};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};

use super::{Asked, Escape, QuestionBox, QuestionView, asking, list, text_field};
use crate::style::{Coloring, Styles};
use crate::testing::{key, render};

/// `questions` drawn with `coloring` on the whole of a terminal of `width` by `height`.
fn drawn_in(questions: &QuestionBox, coloring: Coloring, (width, height): (u16, u16)) -> Buffer {
    let styles = Styles::new(coloring);
    render(width, height, |frame| {
        questions.draw(frame, frame.area(), &styles);
    })
}

/// `questions` in a pop-up, as the console places a sequence's, drawn with `coloring` on a
/// terminal of `size`: the area inside its border and padding, the buffer, and the rows inside,
/// each without its trailing spaces, a rule's row read as `RULE`.
pub(super) fn trail_rows(
    questions: &QuestionBox,
    coloring: Coloring,
    (width, height): (u16, u16),
) -> (Rect, Buffer, Vec<String>) {
    let styles = Styles::new(coloring);
    let mut inner = Rect::default();
    let buffer = render(width, height, |frame| {
        inner = crate::frame::popup(
            frame,
            &crate::text::Naming::from("Set up research-assistant"),
            |width| questions.height(width, &styles),
            Some(questions.placement()),
            &styles,
            |frame, inner| questions.draw(frame, inner, &styles),
        )
        .1;
    });
    let rows = (inner.top()..inner.bottom())
        .map(|y| {
            let text: String = (inner.left()..inner.right())
                .map(|x| buffer[(x, y)].symbol())
                .collect();
            let text = text.trim_end();
            if text.starts_with('─') {
                "RULE".to_owned()
            } else {
                text.to_owned()
            }
        })
        .collect();
    (inner, buffer, rows)
}

/// The server `name` of the spec's samples, the `at`th of 2, with `details`.
pub(super) fn server(name: &str, at: usize, details: &[&str]) -> Arc<PartFraming> {
    Arc::new(PartFraming {
        label: "MCP server".to_owned(),
        name: name.to_owned(),
        of: Some((at, 2)),
        details: details.iter().map(|detail| (*detail).to_owned()).collect(),
        rows: Vec::new(),
        server: Some(name.to_owned()),
    })
}

/// The part of the spec's fix sample: the registry server `brave-search`.
pub(super) fn brave_search() -> Arc<PartFraming> {
    server(
        "brave-search",
        1,
        &[
            "io.github.brave/brave-search-mcp-server 2.2.0",
            "https://brave.example/mcp",
        ],
    )
}

/// `asked`, framed by `part`, the input `item` with `hint`, and `question`.
pub(super) fn framed(
    asked: Asked,
    part: &Arc<PartFraming>,
    item: Option<(&str, &str)>,
    question: &str,
) -> QuestionView {
    QuestionView::new(asked, Escape::GoesBack).framed(Some(Framing {
        part: Some(Arc::clone(part)),
        item: item.map(|(name, hint)| ItemFraming {
            kind: ItemKind::Input,
            name: name.to_owned(),
            hint: Some(hint.to_owned()),
            key: name.to_owned(),
        }),
        question: question.to_owned(),
        refused: None,
        allowance: None,
        placeholder: None,
    }))
}

/// The six choices of an input's source.
pub(super) const SOURCES: [&str; 6] = [
    "1Password reference",
    "Bitwarden item",
    "AWS Secrets Manager ARN",
    "Command",
    "Environment variable",
    "File",
];

/// The spec's setup walk at an input's source: `api_key`'s questions under the remote
/// `brave-search`, its first two answered.
fn walk_at_source() -> QuestionBox {
    let part = server("brave-search", 1, &["remote", "https://brave.example/mcp"]);
    let item = Some(("api_key", "Your Brave Search API key · required · secret"));
    let mut questions = QuestionBox::default();
    questions.ask(framed(
        list("Which?", &["Use slack-work", "New values"]),
        &part,
        None,
        "Which values does it use?",
    ));
    questions.handle(key(KeyCode::Down));
    questions.handle(key(KeyCode::Enter));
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
    questions
}

#[test]
fn the_trail_reads_as_steps() {
    let questions = walk_at_source();
    let sample = [
        "MCP server  brave-search  1 of 2  remote · https://brave.example/mcp",
        "Input       api_key  Your Brave Search API key · required · secret",
        "RULE",
        "◇ Which values does it use?",
        "│ New values",
        "◇ How do you want to provide it?",
        "│ Give its source",
        "◆ Where is the value?",
        "│ › 1. 1Password reference",
        "│   2. Bitwarden item",
        "│   3. AWS Secrets Manager ARN",
        "│   4. Command",
        "│   5. Environment variable",
        "│   6. File",
        "└",
    ];

    let (inner, buffer, rows) = trail_rows(&questions, Coloring::On, (80, 40));
    assert_eq!(rows, sample);
    let at = |x: u16, y: u16| &buffer[(inner.x + x, inner.y + y)];
    let bold = |x, y| at(x, y).modifier.contains(Modifier::BOLD);
    let dim = |x, y| at(x, y).modifier.contains(Modifier::DIM);
    assert!(dim(0, 0) && dim(34, 0), "a label and the details are dim");
    assert!(bold(12, 0) && bold(12, 1), "the names are bold");
    assert_eq!(at(0, 3).fg, Color::Green, "an answered step's mark");
    assert!(dim(2, 3), "an answered question");
    let answer = at(2, 4);
    assert!(
        answer.fg == Color::Reset && !answer.modifier.intersects(Modifier::BOLD | Modifier::DIM),
        "an answer in the terminal's color: {answer:?}"
    );
    for (what, x) in [("the mark", 0), ("the question", 2)] {
        assert!(
            at(x, 7).fg == Color::Cyan && bold(x, 7),
            "{what} is cyan and bold"
        );
    }
    for y in [9, 13, 14] {
        assert_eq!(at(0, y).fg, Color::Cyan, "the gutter at row {y}");
    }
    assert_eq!(at(4, 8).bg, Color::Blue, "the selected row");
    assert_eq!(at(4, 9).bg, Color::Reset, "a row not selected");

    let (_, buffer, rows) = trail_rows(&walk_at_source(), Coloring::Off, (80, 40));
    assert_eq!(rows, sample, "with color off");
    let colored = buffer
        .content()
        .iter()
        .filter(|cell| cell.fg != Color::Reset || cell.bg != Color::Reset)
        .count();
    assert_eq!(colored, 0, "with color off");
}

/// What the server `time` of the spec's sample would receive.
fn time_allowance() -> AllowanceView {
    AllowanceView {
        server: "time".to_owned(),
        agent: "research-assistant".to_owned(),
        rows: ServerRows {
            lead: Vec::new(),
            identity: "io.github.example/time 1.0.0".to_owned(),
            registry: None,
            check: None,
            destination: Some(Destination {
                place: McpDestination {
                    kind: McpDestinationKind::Local,
                    url: None,
                    origin: None,
                    command: Some(
                        ["uvx", "mcp-server-time", "--local-timezone", "{timezone}"]
                            .map(str::to_owned)
                            .to_vec(),
                    ),
                },
                method: "pypi:mcp-server-time".to_owned(),
                supported: true,
            }),
            extra: vec![Row::one(
                RowLabel::Inputs,
                "timezone  \"Asia/Tokyo\"".to_owned(),
            )],
        },
        replaces: None,
    }
}

/// `Allow it?` framed with `part` and `allowance`, whose default is yes.
fn allow_it(part: Option<&Arc<PartFraming>>, allowance: AllowanceView) -> QuestionView {
    let asked = Asked::Question(Question::Confirm {
        message: "Allow it?".to_owned(),
        default: ConfirmDefault::Yes,
    });
    QuestionView::new(asked, Escape::GoesBack).framed(Some(Framing {
        part: part.cloned(),
        item: None,
        question: "Allow it?".to_owned(),
        refused: None,
        allowance: Some(allowance),
        placeholder: None,
    }))
}

#[test]
fn the_allowance_step_shows_what_the_server_receives() {
    let time = server("time", 2, &["io.github.example/time 1.0.0", "uvx"]);
    let mut questions = QuestionBox::default();
    questions.ask(framed(
        list("Which?", &["New values", "Skip"]),
        &time,
        None,
        "Which values does it use?",
    ));
    questions.handle(key(KeyCode::Enter));
    questions.ask(framed(
        list("Choose a value:", &["UTC", "Asia/Tokyo"]),
        &time,
        Some(("timezone", "Your time zone · required")),
        "Choose a value",
    ));
    questions.handle(key(KeyCode::Down));
    questions.handle(key(KeyCode::Enter));
    questions.ask(allow_it(Some(&time), time_allowance()));

    let (_, _, rows) = trail_rows(&questions, Coloring::On, (80, 40));
    assert_eq!(
        rows,
        [
            "MCP server  time  2 of 2  io.github.example/time 1.0.0 · uvx",
            "RULE",
            "◇ Which values does it use?",
            "│ New values",
            "◇ timezone  Choose a value",
            "│ Asia/Tokyo",
            "◆ Allow it?",
            "│ MCP server \"time\" of research-assistant would receive:",
            "│   Server   io.github.example/time 1.0.0",
            "│   Command  uvx",
            "│   Args     mcp-server-time --local-timezone '{timezone}'",
            "│   Inputs   timezone  \"Asia/Tokyo\"",
            "│ ○ Allow    ● Don't allow",
            "└",
        ]
    );
    // `Don't allow` is selected at first, whatever the walk's default.
    assert!(matches!(
        questions.handle(key(KeyCode::Enter)),
        Some(super::Reply::Answer(pandra_ops::Answer::No))
    ));
}

#[test]
fn an_allowances_replacement_ends_its_rows() {
    let allowance = AllowanceView {
        replaces: Some("the remote https://slack.corp.example/mcp".to_owned()),
        ..time_allowance()
    };
    let mut questions = QuestionBox::default();
    questions.ask(allow_it(None, allowance));

    // 54 columns inside the pop-up: the sentence wraps in the gutter.
    let (_, _, rows) = trail_rows(&questions, Coloring::On, (60, 40));
    assert_eq!(
        rows[7..11],
        [
            "│   Inputs   timezone  \"Asia/Tokyo\"",
            "│   Replaces the agent's server with the remote",
            "│   https://slack.corp.example/mcp.",
            "│ ○ Allow    ● Don't allow",
        ]
    );
}

#[test]
fn another_items_step_is_named_at_the_same_width() {
    let slack = server("slack", 1, &[]);
    let tenant = Some(("tenant-id", "Slack workspace ID · required"));
    let value = || text_field("Value", pandra_ops::TextCheck::Any);
    let mut questions = QuestionBox::default();
    questions.ask(framed(
        list("Set it?", &["Type a value", "Skip"]),
        &slack,
        tenant,
        "Set it?",
    ));
    trail_rows(&questions, Coloring::On, (80, 40));
    questions.handle(key(KeyCode::Enter));
    questions.ask(framed(value(), &slack, tenant, "Value"));
    trail_rows(&questions, Coloring::On, (80, 40));
    super::typed(&mut questions, "T0123");
    questions.handle(key(KeyCode::Enter));
    questions.ask(framed(
        list("How?", &["Type or paste the value"]),
        &slack,
        Some(("token", "Slack bot token · required · secret")),
        "How do you want to provide it?",
    ));

    let (_, _, rows) = trail_rows(&questions, Coloring::On, (80, 40));
    assert_eq!(
        rows[3..9],
        [
            "◇ tenant-id  Set it?",
            "│ Type a value",
            "◇ tenant-id  Value",
            "│ T0123",
            "◆ How do you want to provide it?",
            "│ › 1. Type or paste the value",
        ]
    );
    // Escape goes back to `tenant-id`'s value, whose earlier step is its own item's again.
    questions.handle(key(KeyCode::Esc));
    questions.ask(framed(value(), &slack, tenant, "Value"));
    let (_, _, rows) = trail_rows(&questions, Coloring::On, (80, 40));
    assert_eq!(
        rows[3..6],
        ["◇ Set it?", "│ Type a value", "◆ Value  optional"]
    );
}

#[test]
fn a_finished_part_leaves_the_trail() {
    let slack = server("slack", 1, &[]);
    let time = server("time", 2, &[]);
    let which = |part| {
        framed(
            list("Which?", &["New values"]),
            part,
            None,
            "Which values does it use?",
        )
    };
    let allow = || framed(list("Allow?", &["Yes"]), &slack, None, "Allow it?");
    let mut questions = QuestionBox::default();
    questions.ask(which(&slack));
    questions.handle(key(KeyCode::Enter));
    questions.ask(allow());
    questions.handle(key(KeyCode::Enter));
    questions.ask(which(&time));

    let (_, _, rows) = trail_rows(&questions, Coloring::On, (80, 40));
    assert_eq!(
        rows[..4],
        [
            "MCP server  time  2 of 2",
            "RULE",
            "◆ Which values does it use?",
            "│ › 1. New values",
        ]
    );
    // Escape back to `slack`'s last question brings its steps back.
    questions.handle(key(KeyCode::Esc));
    questions.ask(allow());
    let (_, _, rows) = trail_rows(&questions, Coloring::On, (80, 40));
    assert_eq!(
        rows[..5],
        [
            "MCP server  slack  1 of 2",
            "RULE",
            "◇ Which values does it use?",
            "│ New values",
            "◆ Allow it?",
        ]
    );
}

#[test]
fn a_part_after_another_starts_its_trail_again() {
    let mut questions = QuestionBox::default();
    questions.ask(
        QuestionView::new(list("Value", &["general"]), Escape::GoesBack).framed(Some(Framing {
            part: None,
            item: Some(ItemFraming {
                kind: ItemKind::Variable,
                name: "SLACK_CHANNEL".to_owned(),
                key: "SLACK_CHANNEL".to_owned(),
                hint: None,
            }),
            question: "Value".to_owned(),
            refused: None,
            allowance: None,
            placeholder: None,
        })),
    );
    questions.handle(key(KeyCode::Enter));
    // The target's questions come without a framing, as `config setup` asks them.
    questions.ask(QuestionView::new(
        list("Which target runs notifier?", &["work"]),
        Escape::GoesBack,
    ));

    let (_, _, rows) = trail_rows(&questions, Coloring::On, (80, 40));
    assert_eq!(
        rows[..3],
        ["◆ Which target runs notifier?", "│ › 1. work", "└"],
        "{rows:#?}"
    );

    // The login's questions, then the target's name, as a new target asks them: coming back to
    // the target after the login starts its trail again.
    questions.handle(key(KeyCode::Enter));
    let login = Arc::new(PartFraming {
        label: "Login".to_owned(),
        name: "anthropic api-key (ANTHROPIC_API_KEY)".to_owned(),
        of: None,
        details: Vec::new(),
        rows: Vec::new(),
        server: None,
    });
    questions.ask(framed(
        list("How?", &["Use a saved secret"]),
        &login,
        None,
        "How do you want to provide it?",
    ));
    questions.handle(key(KeyCode::Enter));
    questions.ask(QuestionView::new(
        list("Target name", &["claude-code"]),
        Escape::GoesBack,
    ));

    let (_, _, rows) = trail_rows(&questions, Coloring::On, (80, 40));
    assert_eq!(
        rows[..3],
        ["◆ Target name", "│ › 1. claude-code", "└"],
        "{rows:#?}"
    );
}

#[test]
fn a_header_row_is_cut_from_its_details() {
    let part = server("slack", 1, &[&"d".repeat(100)]);
    let mut questions = QuestionBox::default();
    questions.ask(framed(list("Value", &["one"]), &part, None, "Value"));
    // The pop-up is 58 columns wide at 60, 54 inside its border and padding.
    let (_, _, rows) = trail_rows(&questions, Coloring::On, (60, 40));
    assert_eq!(
        rows[0],
        format!("MCP server  slack  1 of 2  {}…", "d".repeat(26))
    );

    let long = format!("{}TAIL", "n".repeat(196));
    let mut questions = QuestionBox::default();
    questions.ask(
        QuestionView::new(list("Value", &["one"]), Escape::GoesBack).framed(Some(Framing {
            part: None,
            item: Some(ItemFraming {
                kind: ItemKind::Input,
                name: long.clone(),
                key: long,
                hint: Some("the hint".to_owned()),
            }),
            question: "Value".to_owned(),
            refused: None,
            allowance: None,
            placeholder: None,
        })),
    );
    let (_, _, rows) = trail_rows(&questions, Coloring::On, (60, 40));
    assert_eq!(rows[0], format!("Input  {}…", "n".repeat(46)));
}

#[test]
fn a_list_marks_its_row_with_the_bar() {
    let mut questions = asking(
        list("Where is the value?", &["Command", "File"]),
        Escape::Cancels,
    );
    questions.handle(key(KeyCode::Down));
    // The bar's background, and its modifier.
    for (coloring, bar, modifier) in [
        (Coloring::On, Color::Blue, Modifier::BOLD),
        (Coloring::Off, Color::Reset, Modifier::REVERSED),
    ] {
        let marked =
            |cell: &ratatui::buffer::Cell| cell.bg == bar && cell.modifier.contains(modifier);
        let buffer = drawn_in(&questions, coloring, (40, 24));
        assert_eq!(
            crate::testing::lines(&buffer)[..3],
            ["◆ Where is the value?", "│   1. Command", "│ › 2. File"],
            "{coloring:?}"
        );
        for x in 2..8 {
            assert!(marked(&buffer[(x, 2)]), "{coloring:?}: the bar at {x}");
            assert!(!marked(&buffer[(x, 1)]), "{coloring:?}: no bar at {x}");
        }
    }
}

#[test]
fn a_question_asked_again_replaces_its_answer_and_shows_the_reason_under_its_field() {
    let slack = server("slack", 1, &[]);
    let command = |refused: Option<&str>| {
        QuestionView::new(
            text_field("Command", pandra_ops::TextCheck::NotBlank),
            Escape::GoesBack,
        )
        .framed(Some(Framing {
            part: Some(Arc::clone(&slack)),
            item: None,
            question: "Command that prints the value".to_owned(),
            refused: refused.map(str::to_owned),
            allowance: None,
            placeholder: None,
        }))
    };
    let mut questions = QuestionBox::default();
    questions.ask(framed(
        list("Where?", &["Command"]),
        &slack,
        None,
        "Where is the value?",
    ));
    questions.handle(key(KeyCode::Enter));
    questions.ask(command(None));
    super::typed(&mut questions, "my-token-cmd");
    questions.handle(key(KeyCode::Enter));
    questions.take_back();
    questions.ask(command(Some(
        "`my-token-cmd` failed (exit 1)\nTo sign in:\n  my-login",
    )));

    let (_, _, rows) = trail_rows(&questions, Coloring::On, (80, 40));
    let at = rows
        .iter()
        .position(|row| row == "◇ Where is the value?")
        .expect("the answered kind");
    assert_eq!(
        rows[at..at + 7],
        [
            "◇ Where is the value?",
            "│ Command",
            "◆ Command that prints the value  required",
            "│ ›",
            "│ `my-token-cmd` failed (exit 1)",
            "│ To sign in:",
            "│   my-login",
        ]
    );
    super::typed(&mut questions, "x");
    let (_, _, rows) = trail_rows(&questions, Coloring::On, (80, 40));
    assert_eq!(rows[at + 3..at + 5], ["│ › x", "└"]);
}

/// The first question of `form` in a pop-up of 80 by 24: the rows inside it.
fn first_question(form: &crate::forms::Form, facts: &crate::forms::Facts) -> Vec<String> {
    let field = form.current(facts).expect("a field to ask");
    let mut questions = QuestionBox::default();
    questions.ask(QuestionView::new(field.asked, Escape::GoesBack).framed(field.framing));
    trail_rows(&questions, Coloring::Off, (80, 24)).2
}

#[test]
fn a_forms_question_stands_above_its_answer() {
    use crate::forms::mcp::McpForm;
    use crate::forms::secret::SecretForm;
    use crate::forms::shared::Sharing;
    use crate::forms::target::{TargetEdit, TargetField};
    use crate::forms::variable::VariableForm;
    use crate::forms::{Facts, Form};
    use pandra_protocol::HarnessKind;

    let sandbox = crate::testing::Sandbox::new();
    sandbox.project(
        "notifier",
        "[mcp-servers.slack]\nurl = \"https://mcp.slack.com/mcp\"\nheaders.X-Tenant = \"{tenant}\"\n\n[mcp-servers.slack.inputs.tenant]\nrequired = true\n",
    );
    sandbox.config("");
    let shown = crate::testing::block_on(pandra_ops::config_show_agent(
        &sandbox.context(),
        "notifier".to_owned(),
    ))
    .expect("the agent's configuration");
    let server = shown.servers[0].server.clone();
    let rows: [(&str, Form, Option<&str>); 4] = [
        (
            "variable",
            Form::new(VariableForm {
                agent: "notifier".to_owned(),
                identity: "notifier".to_owned(),
                var: "SLACK_CHANNEL".to_owned(),
                secret: false,
                hint: None,
            }),
            Some("Variable  SLACK_CHANNEL"),
        ),
        (
            "secret",
            Form::new(SecretForm {
                existing: Some("tok".to_owned()),
                ..SecretForm::default()
            }),
            None,
        ),
        (
            "mcp_input",
            Form::new(McpForm::new(
                "notifier-slack".to_owned(),
                "notifier".to_owned(),
                "notifier".to_owned(),
                &server,
            )),
            Some("Input  tenant  required"),
        ),
        (
            "target_edit",
            Form::new(TargetEdit {
                name: "opus".to_owned(),
                harness: HarnessKind::ClaudeCode,
                field: TargetField::Effort,
                current: None,
                sharing: Sharing::default(),
            }),
            None,
        ),
    ];
    for (label, form, header) in rows {
        let rows = first_question(&form, &Facts::default());
        let asked = rows
            .iter()
            .position(|row| row.starts_with("◆ "))
            .unwrap_or_else(|| panic!("{label}: no question: {rows:#?}"));
        // Above the question stand only the header of what it is about and its rule.
        let above: Vec<&str> = header.into_iter().chain(header.map(|_| "RULE")).collect();
        assert_eq!(
            rows[..asked],
            above,
            "{label}: above the question: {rows:#?}"
        );
        assert!(
            rows[asked + 1].starts_with("│ ›"),
            "{label}: the row after the question answers it: {rows:#?}"
        );
    }
}
