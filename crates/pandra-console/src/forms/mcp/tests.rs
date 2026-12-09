use std::fmt::Write as _;

use pandra_ops::config_show_agent;
use pandra_protocol::PlannedMcpServer;
use ratatui::crossterm::event::KeyCode;

use crate::app::App;
use crate::forms::mcp::McpForm;
use crate::forms::variable::VariableForm;
use crate::forms::{Form, FormScreen, Kind};
use crate::style::Coloring;
use crate::testing::{
    Sandbox, answer_field as answer, block_on, choose, drawn, file, key, settle, shown, text,
    type_text, wait_until,
};

/// A remote server whose token is a whole header value and whose tenant is a header's.
const SLACK: &str = r#"
[mcp-servers.slack]
url = "https://mcp.slack.com/mcp"
headers.Authorization = "{token}"
headers.X-Tenant = "{tenant}"

[mcp-servers.slack.inputs.token]
secret = true
required = true

[mcp-servers.slack.inputs.tenant]
required = true

[env.SLACK_CHANNEL]
description = "channel to post to"
"#;

/// The configuration the tests start from: one secret to pick.
const CONFIG: &str = "[secrets.tok]\nenv = \"TOK\"\n";

fn open(app: &mut App, kind: impl Kind + 'static) {
    app.push(Box::new(FormScreen::new(
        "MCP server slack",
        Form::new(kind),
    )));
    settle(app);
}

/// The sandbox with the agent `notifier`, whose server `slack` has no configuration.
fn notifier() -> (Sandbox, PlannedMcpServer) {
    let sandbox = Sandbox::new();
    sandbox.project("notifier", SLACK);
    sandbox.config(CONFIG);
    let shown = block_on(config_show_agent(&sandbox.context(), "notifier".to_owned()))
        .expect("the agent's configuration");
    let server = shown.servers[0].server.clone();
    (sandbox, server)
}

fn slack_form(server: &PlannedMcpServer) -> McpForm {
    McpForm::new(
        "notifier-slack".to_owned(),
        "notifier".to_owned(),
        "notifier".to_owned(),
        server,
    )
}

/// From the form to the allowance screen, with `tok` as the token.
fn to_the_allowance(app: &mut App) {
    answer(app, "T0123");
    choose(app, "tok");
    choose(app, "Send it as Bearer <value>");
    wait_until(app, |shown| shown.contains("● Don't allow"));
}

#[test]
fn a_server_row_creates_its_configuration_and_allows_it() {
    let (sandbox, server) = notifier();
    let mut app = sandbox.app(Coloring::On);
    open(&mut app, slack_form(&server));
    to_the_allowance(&mut app);
    let screen = shown(&mut app);
    for line in [
        "  Server  ",
        "  URL     https://mcp.slack.com/mcp",
        "  Inputs  ",
    ] {
        assert!(screen.contains(line), "{line}: {screen}");
    }
    assert!(
        screen.contains("pandra config mcp set notifier-slack --agent notifier --server slack"),
        "{screen}"
    );
    assert_eq!(file(&sandbox), CONFIG, "nothing before y");
    crate::testing::confirm(&mut app);
    settle(&mut app);
    let written = file(&sandbox);
    for line in [
        "[mcp.notifier-slack]",
        "mcp.slack = \"notifier-slack\"",
        "[allowed-servers.",
    ] {
        assert!(written.contains(line), "{line}: {written}");
    }
}

#[test]
fn the_allowance_needs_its_own_yes() {
    // `y` and the arrows only select `Allow`; Enter on `Don't allow` goes back.
    let rows: [(&str, &[KeyCode]); 3] = [
        ("Enter", &[KeyCode::Enter]),
        (
            "y, n, then Enter",
            &[KeyCode::Char('y'), KeyCode::Char('n'), KeyCode::Enter],
        ),
        (
            "Left, Right, then Enter",
            &[KeyCode::Left, KeyCode::Right, KeyCode::Enter],
        ),
    ];
    for (row, pressed) in rows {
        let (sandbox, server) = notifier();
        let mut app = sandbox.app(Coloring::On);
        open(&mut app, slack_form(&server));
        to_the_allowance(&mut app);
        for &code in pressed {
            app.key(key(code));
            assert!(!app.busy(), "{row}: {code:?} runs nothing");
            assert_eq!(file(&sandbox), CONFIG, "{row}: {code:?}");
        }
        assert!(
            !shown(&mut app).contains("Allow it?"),
            "{row}: back to the form"
        );
    }
}

#[test]
fn a_new_secret_in_the_mcp_form_saves_with_it() {
    let (sandbox, server) = notifier();
    let mut app = sandbox.app(Coloring::On);
    open(&mut app, slack_form(&server));
    answer(&mut app, "T0123");
    choose(&mut app, "+ New secret");
    answer(&mut app, "tok2");
    choose(&mut app, "Give its source");
    choose(&mut app, "Environment variable");
    answer(&mut app, "TOK2");
    choose(&mut app, "tok2");
    choose(&mut app, "Send the value as it is");
    wait_until(&mut app, |shown| shown.contains("● Don't allow"));
    crate::testing::confirm(&mut app);
    settle(&mut app);
    let written = file(&sandbox);
    for line in ["[secrets.tok2]", "env = \"TOK2\"", "{ secret = \"tok2\" }"] {
        assert!(written.contains(line), "{line}: {written}");
    }
}

#[test]
fn a_variable_takes_a_value_or_a_secret() {
    for (row, line) in [
        ("Type a value", "env.SLACK_CHANNEL = \"alerts\""),
        ("Use a secret", "env.SLACK_CHANNEL = { secret = \"tok\" }"),
    ] {
        let (sandbox, _) = notifier();
        let mut app = sandbox.app(Coloring::On);
        open(
            &mut app,
            VariableForm {
                agent: "notifier".to_owned(),
                identity: "notifier".to_owned(),
                var: "SLACK_CHANNEL".to_owned(),
                secret: false,
                hint: None,
            },
        );
        choose(&mut app, row);
        if row == "Type a value" {
            answer(&mut app, "alerts");
        } else {
            choose(&mut app, "tok");
        }
        wait_until(&mut app, |shown| {
            shown.contains("The same change from a shell")
        });
        app.key(key(KeyCode::Enter));
        settle(&mut app);
        let written = file(&sandbox);
        assert!(written.contains(line), "{row}: {written}");
    }
}

#[test]
fn a_packages_input_name_is_shown_escaped() {
    let (sandbox, mut server) = notifier();
    server.inputs[0].name = "evil\nAllow it? [y/N]\u{202e}".to_owned();
    let mut app = sandbox.app(Coloring::On);
    open(&mut app, slack_form(&server));
    let screen = shown(&mut app);
    assert!(
        screen.contains("evil\\nAllow it? [y/N]\\u{202e}"),
        "{screen}"
    );
    assert!(!screen.contains('\u{202e}'), "{screen}");
    assert!(!screen.lines().any(|line| line.trim() == "y/N"), "{screen}");
}

#[test]
fn a_secret_whose_picker_was_left_behind_is_not_saved() {
    let (sandbox, _) = notifier();
    let mut app = sandbox.app(Coloring::On);
    open(
        &mut app,
        VariableForm {
            agent: "notifier".to_owned(),
            identity: "notifier".to_owned(),
            var: "SLACK_CHANNEL".to_owned(),
            secret: false,
            hint: None,
        },
    );
    choose(&mut app, "Use a secret");
    choose(&mut app, "+ New secret");
    answer(&mut app, "dropped");
    choose(&mut app, "Give its source");
    choose(&mut app, "Environment variable");
    answer(&mut app, "DROPPED");
    // Back at the picker, then at `How is it set?`, which now takes a value instead.
    app.key(key(KeyCode::Esc));
    app.key(key(KeyCode::Up));
    choose(&mut app, "Type a value");
    answer(&mut app, "alerts");
    wait_until(&mut app, |shown| {
        shown.contains("The same change from a shell")
    });
    assert!(!shown(&mut app).contains("dropped"), "{}", shown(&mut app));
    app.key(key(KeyCode::Enter));
    settle(&mut app);
    let written = file(&sandbox);
    assert!(
        written.contains("env.SLACK_CHANNEL = \"alerts\""),
        "{written}"
    );
    assert!(!written.contains("dropped"), "{written}");
}

#[test]
fn two_new_secrets_of_one_list_take_different_names() {
    let (sandbox, _) = notifier();
    let mut app = sandbox.app(Coloring::On);
    open(
        &mut app,
        VariableForm {
            agent: "notifier".to_owned(),
            identity: "notifier".to_owned(),
            var: "SLACK_CHANNEL".to_owned(),
            secret: true,
            hint: None,
        },
    );
    choose(&mut app, "+ New secret");
    answer(&mut app, "dup");
    choose(&mut app, "Give its source");
    choose(&mut app, "Environment variable");
    answer(&mut app, "DUP");
    // The picker comes back with `dup`; a second new secret may not take its name.
    choose(&mut app, "+ New secret");
    answer(&mut app, "dup");
    let screen = shown(&mut app);
    assert!(
        screen.contains("another input of this command uses secret dup"),
        "{screen}"
    );
}

#[test]
fn every_warning_of_a_save_shows_at_the_narrowest_width() {
    let sandbox = Sandbox::new();
    let mut inputs = String::new();
    for input in ["a", "b", "c"] {
        let _ = write!(
            inputs,
            "\n[mcp-servers.trio.inputs.{input}]\nsecret = true\nrequired = true\n"
        );
    }
    sandbox.project(
        "trio",
        &format!(
            "\n[mcp-servers.trio]\nurl = \"https://trio.example/mcp\"\nheaders.X-A = \"key {{a}}\"\nheaders.X-B = \"key {{b}}\"\nheaders.X-C = \"key {{c}}\"\n{inputs}"
        ),
    );
    sandbox.config("");
    let shown_agent = block_on(config_show_agent(&sandbox.context(), "trio".to_owned()))
        .expect("the agent's configuration");
    let form = McpForm::new(
        "trio-trio".to_owned(),
        "trio".to_owned(),
        "trio".to_owned(),
        &shown_agent.servers[0].server,
    );
    let mut app = sandbox.app(Coloring::On);
    open(&mut app, form);
    let vars = [
        ("sa", "FIRST_VARIABLE_NOT_SET"),
        ("sb", "SECOND_VARIABLE_NOT_SET"),
        ("sc", "THIRD_VARIABLE_NOT_SET"),
    ];
    for (secret, var) in vars {
        choose(&mut app, "+ New secret");
        answer(&mut app, secret);
        choose(&mut app, "Give its source");
        choose(&mut app, "Environment variable");
        answer(&mut app, var);
        choose(&mut app, secret);
    }
    wait_until(&mut app, |shown| shown.contains("● Don't allow"));
    crate::testing::confirm(&mut app);
    settle(&mut app);
    // Each warning is read whole at 60 by 15, scrolling down as far as needed.
    let mut seen = String::new();
    for _ in 0..20 {
        seen.push_str(&text(&drawn(&mut app, 60, 15)));
        app.key(key(KeyCode::Down));
    }
    for (_, var) in vars {
        assert!(seen.contains(var), "{var}: {seen}");
    }
}

/// A remote server whose timezone is one of two choices, a header's value.
const CLOCK: &str = r#"
[mcp-servers.clock]
url = "https://clock.example/mcp"
headers.X-Timezone = "{timezone}"

[mcp-servers.clock.inputs.timezone]
description = "Your timezone"
required = true
choices = ["UTC", "UTC+4"]
"#;

/// The sandbox with the agent `notifier`, whose definition adds `tables`, and its first server.
fn clock(tables: &str) -> (Sandbox, PlannedMcpServer) {
    let sandbox = Sandbox::new();
    sandbox.project("notifier", tables);
    sandbox.config("");
    let shown = block_on(config_show_agent(&sandbox.context(), "notifier".to_owned()))
        .expect("the agent's configuration");
    let server = shown.servers[0].server.clone();
    (sandbox, server)
}

#[test]
fn the_mcp_form_chooses_a_value_with_choices() {
    let (sandbox, server) = clock(CLOCK);
    let mut app = sandbox.app(Coloring::On);
    open(
        &mut app,
        McpForm::new(
            "notifier-clock".to_owned(),
            "notifier".to_owned(),
            "notifier".to_owned(),
            &server,
        ),
    );
    wait_until(&mut app, |shown| shown.contains("Choose a value:"));
    choose(&mut app, "UTC+4");
    wait_until(&mut app, |shown| shown.contains("● Don't allow"));
    crate::testing::confirm(&mut app);
    settle(&mut app);
    let written = file(&sandbox);
    assert!(written.contains("inputs.timezone = \"UTC+4\""), "{written}");
}

#[test]
fn the_mcp_form_narrows_a_long_list_by_typing() {
    let zones = r#"choices = ["Africa/Cairo", "America/Chicago", "America/New_York", "Asia/Dubai", "Asia/Kolkata", "Asia/Tokyo", "Australia/Sydney", "Europe/Berlin", "Europe/London", "Pacific/Auckland", "UTC"]"#;
    let (sandbox, server) = clock(&CLOCK.replace("choices = [\"UTC\", \"UTC+4\"]", zones));
    let mut app = sandbox.app(Coloring::On);
    open(
        &mut app,
        McpForm::new(
            "notifier-clock".to_owned(),
            "notifier".to_owned(),
            "notifier".to_owned(),
            &server,
        ),
    );
    wait_until(&mut app, |shown| shown.contains("Choose a value:"));
    // `j` and `k` are text in a list that typing narrows, as `q` is.
    type_text(&mut app, "tok");
    let screen = shown(&mut app);
    assert!(screen.contains("Asia/Tokyo"), "{screen}");
    assert!(!screen.contains("Europe/Berlin"), "{screen}");
    app.key(key(KeyCode::Enter));
    wait_until(&mut app, |shown| shown.contains("● Don't allow"));
    crate::testing::confirm(&mut app);
    settle(&mut app);
    let written = file(&sandbox);
    assert!(
        written.contains("inputs.timezone = \"Asia/Tokyo\""),
        "{written}"
    );
}

#[test]
fn an_input_shows_its_hint_and_its_default() {
    let (sandbox, server) =
        clock(&CLOCK.replace("choices = [\"UTC\", \"UTC+4\"]", "default = \"UTC\""));
    let mut app = sandbox.app(Coloring::On);
    open(
        &mut app,
        McpForm::new(
            "notifier-clock".to_owned(),
            "notifier".to_owned(),
            "notifier".to_owned(),
            &server,
        ),
    );
    let buffer = drawn(&mut app, 160, 60);
    let lines = crate::testing::lines(&buffer);
    // The cell where `word` starts, on the first line that holds `line`.
    let at = |line: &str, word: &str| {
        let y = lines
            .iter()
            .position(|shown| shown.contains(line))
            .unwrap_or_else(|| panic!("no line holds {line}: {lines:#?}"));
        let start = lines[y].find(line).expect("the line") + line.find(word).expect("the word");
        let x = lines[y][..start].chars().count();
        buffer[(
            u16::try_from(x).expect("a column"),
            u16::try_from(y).expect("a row"),
        )]
            .clone()
    };
    // The hint under the input's name dim, and the default the field's text.
    let dim = ratatui::style::Modifier::DIM;
    let hint = at("Your timezone · required", "Your");
    assert!(hint.modifier.contains(dim), "the hint: {hint:?}");
    let default = at("│ › UTC", "UTC");
    assert!(!default.modifier.contains(dim), "the default: {default:?}");
    // Enter answers the default the field holds.
    app.key(key(KeyCode::Enter));
    wait_until(&mut app, |shown| shown.contains("● Don't allow"));
    crate::testing::confirm(&mut app);
    settle(&mut app);
    let written = file(&sandbox);
    assert!(written.contains("inputs.timezone = \"UTC\""), "{written}");
}

#[test]
fn an_optional_number_is_set_as_the_walk_sets_it() {
    let (sandbox, server) = clock(
        "\n[mcp-servers.clock]\nurl = \"https://clock.example/mcp\"\nheaders.X-Offset = \"{offset}\"\n\n[mcp-servers.clock.inputs.offset]\nformat = \"number\"\n",
    );
    let mut app = sandbox.app(Coloring::On);
    open(
        &mut app,
        McpForm::new(
            "notifier-clock".to_owned(),
            "notifier".to_owned(),
            "notifier".to_owned(),
            &server,
        ),
    );
    wait_until(&mut app, |shown| shown.contains("Set it?"));
    choose(&mut app, "Type a value");
    answer(&mut app, "ten");
    // The refusal on a line of its own, apart from the hint's `optional, a number`.
    wait_until(&mut app, |shown| shown.contains("┃ │ a number"));
    app.key(ratatui::crossterm::event::KeyEvent::new(
        KeyCode::Char('u'),
        ratatui::crossterm::event::KeyModifiers::CONTROL,
    ));
    answer(&mut app, "10");
    wait_until(&mut app, |shown| shown.contains("● Don't allow"));
    crate::testing::confirm(&mut app);
    settle(&mut app);
    let written = file(&sandbox);
    assert!(written.contains("inputs.offset = \"10\""), "{written}");
}

#[test]
fn a_choice_is_shown_escaped_once_and_saved_raw() {
    let (sandbox, server) = clock(&CLOCK.replace("\"UTC+4\"", "'say \"hi\"'"));
    let mut app = sandbox.app(Coloring::On);
    open(
        &mut app,
        McpForm::new(
            "notifier-clock".to_owned(),
            "notifier".to_owned(),
            "notifier".to_owned(),
            &server,
        ),
    );
    wait_until(&mut app, |shown| shown.contains("Choose a value:"));
    app.key(key(KeyCode::Down));
    let cursor = crate::testing::cursor_line(&mut app).expect("a selected row");
    assert_eq!(cursor.trim(), "say \\\"hi\\\"");
    app.key(key(KeyCode::Enter));
    wait_until(&mut app, |shown| shown.contains("● Don't allow"));
    crate::testing::confirm(&mut app);
    settle(&mut app);
    let written = file(&sandbox);
    assert!(
        written.contains("inputs.timezone = 'say \"hi\"'"),
        "{written}"
    );
}

#[test]
fn an_empty_choice_is_a_value_apart_from_leaving_it_unset() {
    let (sandbox, server) = clock(
        &CLOCK
            .replace("required = true\n", "")
            .replace("\"UTC\", \"UTC+4\"", "\"\", \"UTC\""),
    );
    let mut app = sandbox.app(Coloring::On);
    open(
        &mut app,
        McpForm::new(
            "notifier-clock".to_owned(),
            "notifier".to_owned(),
            "notifier".to_owned(),
            &server,
        ),
    );
    wait_until(&mut app, |shown| shown.contains("Leave it unset"));
    // The row under `Leave it unset` is the empty choice.
    app.key(key(KeyCode::Down));
    app.key(key(KeyCode::Enter));
    wait_until(&mut app, |shown| shown.contains("● Don't allow"));
    crate::testing::confirm(&mut app);
    settle(&mut app);
    let written = file(&sandbox);
    assert!(written.contains("inputs.timezone = \"\""), "{written}");
}

#[test]
fn a_list_without_a_choice_says_why() {
    let (sandbox, server) = clock(&CLOCK.replace(
        "choices = [\"UTC\", \"UTC+4\"]",
        "format = \"boolean\"\nchoices = [\"auto\"]",
    ));
    let mut app = sandbox.app(Coloring::On);
    open(
        &mut app,
        McpForm::new(
            "notifier-clock".to_owned(),
            "notifier".to_owned(),
            "notifier".to_owned(),
            &server,
        ),
    );
    wait_until(&mut app, |shown| {
        shown.contains("Its format refuses every choice it declares")
    });
}

#[test]
fn a_secret_inputs_questions_show_its_hint() {
    let sandbox = Sandbox::new();
    sandbox.project(
        "notifier",
        &SLACK.replace(
            "[mcp-servers.slack.inputs.token]\n",
            "[mcp-servers.slack.inputs.token]\ndescription = \"Slack bot token\"\n",
        ),
    );
    sandbox.config(CONFIG);
    let agent = block_on(config_show_agent(&sandbox.context(), "notifier".to_owned()))
        .expect("the agent's configuration");
    let mut app = sandbox.app(Coloring::On);
    open(&mut app, slack_form(&agent.servers[0].server));
    answer(&mut app, "T0123");
    let hint = "Slack bot token · required · secret";
    // The secret's picker, then how it is sent.
    wait_until(&mut app, |shown| shown.contains("Secret"));
    assert!(shown(&mut app).contains(hint), "{}", shown(&mut app));
    choose(&mut app, "tok");
    wait_until(&mut app, |shown| shown.contains("How is it sent?"));
    // Under the same header and hint as the picker's answer, which follows the other input's.
    let popup = crate::testing::popup_lines(&mut app, 160, 60);
    let at = popup
        .iter()
        .position(|line| line.starts_with("Input  token"))
        .unwrap_or_else(|| panic!("no header: {popup:#?}"));
    let steps = [
        "Input  token  Slack bot token · required · secret",
        "◇ tenant  Value",
        "│ T0123",
        "◇ Secret",
        "│ tok  env",
    ];
    assert_eq!(
        popup[at..at + 6],
        [&steps[..], &["◆ How is it sent?"]].concat()
    );
    choose(&mut app, "Another template");
    wait_until(&mut app, |shown| {
        shown.contains("Template, with {} for the value")
    });
    let popup = crate::testing::popup_lines(&mut app, 160, 60);
    assert_eq!(
        popup[at..at + 8],
        [
            &steps[..],
            &[
                "◇ How is it sent?",
                "│ Another template",
                "◆ Template, with {} for the value  required",
            ]
        ]
        .concat()
    );
}

/// The edit of the input `tenant-id` of the MCP configuration `a-slack`, which holds `T0123`,
/// opened for `agent`'s server `slack`, when it names one, with `sharing`.
fn tenant_edit(agent: Option<&str>, sharing: crate::forms::shared::Sharing) -> crate::forms::Form {
    crate::forms::Form::new(crate::forms::mcp::McpEdit {
        name: "a-slack".to_owned(),
        input: "tenant-id".to_owned(),
        secret: false,
        current: Some("T0123".to_owned()),
        format: None,
        assign: agent.map(|agent| crate::forms::mcp::Assign {
            agent: agent.to_owned(),
            identity: agent.to_owned(),
            server: "slack".to_owned(),
        }),
        sharing,
    })
}

/// `Unset` of `KEY`.
fn unset_of(key: &str) -> pandra_ops::ConfigChange {
    pandra_ops::ConfigChange::Unset(pandra_ops::UnsetRequest {
        scope: pandra_ops::Scope::Root,
        key: key.to_owned(),
    })
}

/// `McpUseWhenAccepted` of `name` for `notes`'s server `slack`.
fn use_when_accepted(name: &str) -> pandra_ops::ConfigChange {
    pandra_ops::ConfigChange::McpUseWhenAccepted(pandra_ops::McpUseRequest {
        name: name.to_owned(),
        agent: "notes".to_owned(),
        server: "slack".to_owned(),
    })
}

/// A row of [`an_emptied_input_is_unset`]: its name, the form, the answers, and the changes they
/// give.
type Row<'a> = (
    &'a str,
    crate::forms::Form,
    Vec<pandra_ops::Answer>,
    Vec<pandra_ops::ConfigChange>,
);

#[test]
fn an_emptied_input_is_unset() {
    use pandra_ops::{Answer, ConfigChange, PartKind};

    use crate::forms::shared::Sharing;
    use crate::widgets::question::Reply;

    let shared = Sharing {
        agent: Some(("notes".to_owned(), "notes".to_owned())),
        users: vec!["notes".to_owned(), "other".to_owned()],
    };
    let plain = crate::forms::Facts {
        mcp: vec!["a-slack".to_owned()],
        secrets: vec![["tok".to_owned(), "env".to_owned(), "TOK".to_owned()]],
        ..crate::forms::Facts::default()
    };
    let line = Answer::Text(String::new());
    let rows: [Row<'_>; 3] = [
        (
            "unassigned",
            tenant_edit(None, Sharing::default()),
            vec![line.clone()],
            vec![unset_of("mcp.a-slack.inputs.tenant-id")],
        ),
        (
            "assigned",
            tenant_edit(Some("notes"), Sharing::default()),
            vec![line.clone()],
            vec![
                unset_of("mcp.a-slack.inputs.tenant-id"),
                use_when_accepted("a-slack"),
            ],
        ),
        (
            "shared",
            tenant_edit(Some("notes"), shared),
            // `Copy it as a new MCP configuration for notes`.
            vec![line, Answer::Selected(vec![1])],
            vec![
                ConfigChange::Copy {
                    part: PartKind::Mcp {
                        agent: "notes".to_owned(),
                        server: "slack".to_owned(),
                    },
                    from: "a-slack".to_owned(),
                    to: "a-slack-2".to_owned(),
                },
                unset_of("mcp.a-slack-2.inputs.tenant-id"),
                use_when_accepted("a-slack-2"),
            ],
        ),
    ];
    for (row, mut form, answers, expected) in rows {
        for answer in answers {
            form.answer(&plain, Reply::Answer(answer));
        }
        assert_eq!(
            format!("{:?}", form.changes()),
            format!("{expected:?}"),
            "{row}"
        );
    }
}

#[test]
fn a_declared_input_s_emptied_line_unsets_and_other_text_is_checked() {
    use pandra_ops::Question;

    use crate::widgets::question::Asked;

    let facts = crate::forms::Facts {
        declared: Some(pandra_package::InputDecl {
            description: None,
            is_required: false,
            is_secret: false,
            default: Some("7".to_owned()),
            choices: Vec::new(),
            format: pandra_package::InputFormat::Number,
            fixed: None,
        }),
        ..crate::forms::Facts::default()
    };
    let form = tenant_edit(None, crate::forms::shared::Sharing::default());
    let field = form.current(&facts).expect("the value");
    let Asked::Question(Question::Text {
        default,
        initial,
        check,
        ..
    }) = field.asked
    else {
        panic!("a line: {:?}", field.asked);
    };
    assert_eq!((default, initial.as_str()), (None, "T0123"));
    assert_eq!(check.check(""), Ok(()));
    assert_eq!(check.check("abc"), Err("a number".to_owned()));
}

#[test]
fn an_input_s_pickers_list_only_values() {
    use crate::widgets::question::Asked;
    use pandra_ops::Question;

    let secrets = crate::forms::Facts {
        secrets: vec![
            ["tok".to_owned(), "env".to_owned(), "TOK".to_owned()],
            ["other".to_owned(), "env".to_owned(), "OTHER".to_owned()],
        ],
        ..crate::forms::Facts::default()
    };
    let choices = crate::forms::Facts {
        declared: Some(pandra_package::InputDecl {
            description: None,
            is_required: false,
            is_secret: false,
            default: None,
            choices: vec!["T0123".to_owned(), "T0456".to_owned()],
            format: pandra_package::InputFormat::String,
            fixed: None,
        }),
        ..crate::forms::Facts::default()
    };
    let token = crate::forms::Form::new(crate::forms::mcp::McpEdit {
        name: "a-slack".to_owned(),
        input: "token".to_owned(),
        secret: true,
        current: Some("tok".to_owned()),
        format: None,
        assign: None,
        sharing: crate::forms::shared::Sharing::default(),
    });
    let tenant = tenant_edit(None, crate::forms::shared::Sharing::default());
    // Each row: the form, its facts, and the list's first row.
    for (row, form, facts, first) in [
        ("the secret picker", token, &secrets, "tok"),
        ("the choices", tenant, &choices, "T0123"),
    ] {
        let field = form.current(facts).expect("the list");
        let Asked::Question(Question::Select { choices, .. }) = field.asked else {
            panic!("{row}: a list: {:?}", field.asked);
        };
        assert_eq!(choices[0].cells[0], first, "{row}: {choices:?}");
    }
}
