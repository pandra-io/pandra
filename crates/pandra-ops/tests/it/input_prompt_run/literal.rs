//! The question of an input that takes a typed value: a list of its choices, `true` and `false`
//! for a `boolean`, or a line checked as a number, and the raw value each answer gives.

use pandra_ops::{
    Answer, Choice, LiteralQuestion, Question, Selection, TextCheck, Unset, literal_question,
    literal_value,
};
use pandra_package::{InputDecl, InputFormat};
use pandra_protocol::{ErrorCode, IssueCode, Outcome};
use pandra_test_support::slack_server;
use serde_json::json;

use super::{Fixture, TOKEN, select, text};

fn rows(cells: &[&str]) -> Vec<Choice> {
    cells
        .iter()
        .map(|cell| Choice {
            cells: vec![(*cell).to_owned()],
        })
        .collect()
}

fn list(message: &str, cells: &[&str]) -> Question {
    Question::Select {
        message: message.to_owned(),
        header: Vec::new(),
        choices: rows(cells),
        selection: Selection::One,
        cuttable: vec![0],
        checked: vec![0],
        kept: 0,
    }
}

/// A list of `cells` that typing narrows.
fn narrowed(message: &str, cells: &[&str]) -> Question {
    let Question::Select {
        message,
        header,
        choices,
        cuttable,
        checked,
        ..
    } = list(message, cells)
    else {
        unreachable!("a list")
    };
    Question::Select {
        message,
        header,
        choices,
        selection: Selection::Narrowed,
        cuttable,
        checked,
        kept: 0,
    }
}

fn field(default: Option<&str>, check: TextCheck) -> Question {
    Question::Text {
        message: "Value".to_owned(),
        default: default.map(str::to_owned),
        initial: String::new(),
        check,
    }
}

#[test]
#[expect(clippy::too_many_lines, reason = "one table of rows")]
fn literal_questions_by_declaration() {
    let required = InputDecl {
        is_required: true,
        ..InputDecl::default()
    };
    let raw = format!("\"\\{}", "a".repeat(250));
    let ten = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"];
    let eleven = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k"];
    // The cutoff counts what the input declares, a choice its format refuses included.
    let numbers = ["1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "ten"];
    let owned =
        |cells: &[&str]| -> Vec<String> { cells.iter().map(|&cell| cell.to_owned()).collect() };
    let cases = [
        (
            "ten choices",
            InputDecl {
                choices: owned(&ten),
                ..required.clone()
            },
            Unset::Offered,
            LiteralQuestion {
                question: list("Choose a value:", &[&["Leave it unset"], &ten[..]].concat()),
                values: std::iter::once(None)
                    .chain(owned(&ten).into_iter().map(Some))
                    .collect(),
                hint: "required".to_owned(),
            },
        ),
        (
            "eleven choices",
            InputDecl {
                choices: owned(&eleven),
                ..required.clone()
            },
            Unset::NotOffered,
            LiteralQuestion {
                question: narrowed("Choose a value:", &eleven),
                values: owned(&eleven).into_iter().map(Some).collect(),
                hint: "required".to_owned(),
            },
        ),
        (
            "eleven declared choices, ten of which its format takes",
            InputDecl {
                choices: owned(&numbers),
                format: InputFormat::Number,
                ..required.clone()
            },
            Unset::NotOffered,
            LiteralQuestion {
                question: narrowed("Choose a value:", &numbers[..10]),
                values: owned(&numbers[..10]).into_iter().map(Some).collect(),
                hint: "required · a number".to_owned(),
            },
        ),
        (
            "choices",
            InputDecl {
                choices: vec!["UTC".to_owned(), "UTC+4".to_owned()],
                ..required.clone()
            },
            Unset::NotOffered,
            LiteralQuestion {
                question: list("Choose a value:", &["UTC", "UTC+4"]),
                values: vec![Some("UTC".to_owned()), Some("UTC+4".to_owned())],
                hint: "required".to_owned(),
            },
        ),
        (
            "boolean",
            InputDecl {
                format: InputFormat::Boolean,
                ..required.clone()
            },
            Unset::NotOffered,
            LiteralQuestion {
                question: list("Choose a value:", &["true", "false"]),
                values: vec![Some("true".to_owned()), Some("false".to_owned())],
                hint: "required".to_owned(),
            },
        ),
        (
            "a boolean's choice it refuses",
            InputDecl {
                choices: vec!["true".to_owned(), "auto".to_owned()],
                format: InputFormat::Boolean,
                ..required.clone()
            },
            Unset::NotOffered,
            LiteralQuestion {
                question: list("Choose a value:", &["true"]),
                values: vec![Some("true".to_owned())],
                hint: "required".to_owned(),
            },
        ),
        (
            "a number's choice it refuses",
            InputDecl {
                choices: vec!["ten".to_owned(), "10".to_owned()],
                format: InputFormat::Number,
                ..required.clone()
            },
            Unset::NotOffered,
            LiteralQuestion {
                question: list("Choose a value:", &["10"]),
                values: vec![Some("10".to_owned())],
                hint: "required · a number".to_owned(),
            },
        ),
        (
            "no choice its format takes",
            InputDecl {
                choices: vec!["auto".to_owned()],
                format: InputFormat::Boolean,
                ..required.clone()
            },
            Unset::NotOffered,
            LiteralQuestion {
                question: list("Choose a value:", &[]),
                values: Vec::new(),
                hint: "required".to_owned(),
            },
        ),
        (
            "no choice its format takes, optional",
            InputDecl {
                choices: vec!["ten".to_owned()],
                format: InputFormat::Number,
                ..InputDecl::default()
            },
            Unset::Offered,
            LiteralQuestion {
                question: list("Choose a value:", &["Leave it unset"]),
                values: vec![None],
                hint: "optional · a number".to_owned(),
            },
        ),
        (
            "number",
            InputDecl {
                format: InputFormat::Number,
                ..required
            },
            Unset::NotOffered,
            LiteralQuestion {
                question: field(None, TextCheck::Number),
                values: Vec::new(),
                hint: "required · a number".to_owned(),
            },
        ),
        (
            "default",
            InputDecl {
                default: Some("UTC".to_owned()),
                format: InputFormat::Filepath,
                ..InputDecl::default()
            },
            Unset::NotOffered,
            LiteralQuestion {
                question: field(Some("UTC"), TextCheck::NotEmpty),
                values: Vec::new(),
                hint: "optional · a path".to_owned(),
            },
        ),
        (
            "hint",
            InputDecl {
                description: Some("Your timezone".to_owned()),
                is_secret: true,
                ..InputDecl::default()
            },
            Unset::NotOffered,
            LiteralQuestion {
                question: field(None, TextCheck::NotEmpty),
                values: Vec::new(),
                hint: "Your timezone · optional · secret".to_owned(),
            },
        ),
        (
            "raw choice",
            InputDecl {
                choices: vec![raw.clone(), "UTC".to_owned()],
                ..InputDecl::default()
            },
            Unset::Offered,
            LiteralQuestion {
                question: list("Choose a value:", &["Leave it unset", &raw, "UTC"]),
                values: vec![None, Some(raw), Some("UTC".to_owned())],
                hint: "optional".to_owned(),
            },
        ),
    ];
    for (case, decl, unset, want) in cases {
        assert_eq!(literal_question(&decl, unset), want, "{case}");
    }
}

#[test]
fn a_literal_answer_is_the_raw_value() {
    let raw = format!("\"\\{}", "a".repeat(250));
    let decl = InputDecl {
        choices: vec![raw.clone(), "UTC".to_owned()],
        ..InputDecl::default()
    };
    let chosen = literal_question(&decl, Unset::Offered);
    let typed = literal_question(&InputDecl::default(), Unset::NotOffered);
    let cases = [
        ("the unset row", &chosen, Answer::Selected(vec![0]), None),
        (
            "a cut choice",
            &chosen,
            Answer::Selected(vec![1]),
            Some(raw),
        ),
        ("a typed line", &typed, text("\"x"), Some("\"x".to_owned())),
    ];
    for (case, question, answer, want) in cases {
        assert_eq!(literal_value(question, &answer), want, "{case}");
    }
}

#[test]
fn a_number_input_refuses_what_is_not_a_number() {
    let check = TextCheck::Number;
    assert_eq!(check.check("ten"), Err("a number".to_owned()));
    assert_eq!(check.check("10"), Ok(()));
    assert_eq!(check.check("-1.5e3"), Ok(()));
}

#[tokio::test]
async fn a_run_asks_a_boolean_from_a_list() {
    let mut server = slack_server("1.0.0");
    server["remotes"][0]["headers"][1]["variables"]["tenant-id"]["format"] = json!("boolean");
    let f = Fixture::new(server).await;

    let (outcome, prompter, events) = f
        .run_asking(
            vec![select(1), select(0), select(0), select(0)],
            vec![TOKEN],
            &[],
        )
        .await;

    assert_eq!(outcome.result.outcome, Outcome::Completed, "{:?}", events.0);
    let Question::Select {
        message, choices, ..
    } = &prompter.asked()[0]
    else {
        panic!("a list first: {:?}", prompter.asked());
    };
    assert!(
        message.ends_with("\ntenant-id: Choose a value:"),
        "{message}"
    );
    assert_eq!(*choices, rows(&["true", "false"]));
    assert_eq!(
        f.mcp_json()["mcpServers"]["slack"]["headers"]["X-Tenant"],
        "false"
    );
}

#[tokio::test]
async fn a_run_asks_a_number_again_after_a_word() {
    let mut server = slack_server("1.0.0");
    server["remotes"][0]["headers"][1]["variables"]["tenant-id"]["format"] = json!("number");
    let f = Fixture::new(server).await;

    let (outcome, prompter, events) = f
        .run_asking(
            vec![text("ten"), text("10"), select(0), select(0), select(0)],
            vec![TOKEN],
            &[],
        )
        .await;

    assert_eq!(outcome.result.outcome, Outcome::Completed, "{:?}", events.0);
    let Question::Text { message, check, .. } = &prompter.asked()[1] else {
        panic!("the value asked again: {:?}", prompter.asked());
    };
    assert!(
        message.ends_with("\na number\ntenant-id: Value"),
        "{message}"
    );
    assert_eq!(*check, TextCheck::Number);
    assert_eq!(
        f.mcp_json()["mcpServers"]["slack"]["headers"]["X-Tenant"],
        "10"
    );
}

#[tokio::test]
async fn a_run_refuses_an_input_no_choice_of_which_its_format_takes() {
    let mut server = slack_server("1.0.0");
    let tenant = &mut server["remotes"][0]["headers"][1]["variables"]["tenant-id"];
    tenant["format"] = json!("boolean");
    tenant["choices"] = json!(["auto"]);
    let f = Fixture::new(server).await;

    let (outcome, prompter, events) = f.run_asking(Vec::new(), Vec::new(), &[]).await;

    assert_eq!(outcome.result.outcome, Outcome::Failed);
    let error = super::error(&events);
    assert_eq!(error.code, ErrorCode::PreflightFailed, "{error:?}");
    let codes: Vec<IssueCode> = error.issues.iter().map(|issue| issue.code).collect();
    assert_eq!(codes, [IssueCode::InputInvalid], "{error:?}");
    // The server's rows, as every problem about one server shows them.
    assert_eq!(
        error.issues[0].details.as_ref().expect("details")["identity"],
        json!([
            "Server:    com.slack/slack-mcp 1.0.0",
            format!("Registry:  MCP Registry, {}", f.registry_host()),
            "URL:       https://mcp.slack.com/mcp",
        ])
    );
    assert_eq!(
        prompter.asked(),
        [],
        "nothing is asked of a value none can take"
    );
    assert!(!f.started(), "the harness never starts");
}
