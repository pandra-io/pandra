//! The question of an input that takes a typed value, which the setup walk, a run's missing
//! inputs, and the console's MCP form all ask: one of its choices, `true` or `false` for a
//! `boolean`, or a line checked as its format asks.

use pandra_package::{InputDecl, InputFormat, ServerName, Untrusted, matches_format};
use pandra_protocol::{ErrorCode, Issue, IssueCode};
use serde_json::json;

use crate::OpError;
use crate::config::secret_question::LEAVE_UNSET;
use crate::prompt::{Answer, Choice, Question, Selection, TextCheck};
use crate::server_block::{Row, shown_lines};

/// The most choices an input declares that are listed for the arrow keys alone; more are listed
/// for typing to narrow, as a search's matches are.
pub(crate) const LISTED_CHOICES: usize = 10;

/// Whether a list offers to leave an optional input unset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unset {
    /// The list starts with `Leave it unset`.
    Offered,
    /// The list holds only the values.
    NotOffered,
}

/// The question of one input, the raw value of each of its rows, and the line that says what the
/// input is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiteralQuestion {
    /// A list of the values, or a line of text.
    pub question: Question,
    /// The value of each row of a list, in its order, `None` for `Leave it unset`; empty for a
    /// line of text.
    pub values: Vec<Option<String>>,
    /// The input's description, then `required` or `optional`, `secret`, and `a number` or
    /// `a path`, such as `Your timezone; optional`, package text escaped.
    pub hint: String,
}

/// The question of an input that `decl` declares, its message the question alone, which the
/// caller puts after the input's name: `Choose a value:` over its choices that its format takes,
/// which can leave none, or over `true` and `false` for a `boolean` without choices, each row the
/// raw value, which the prompter escapes, and `Leave it unset` first when `unset` offers it, a
/// list that typing narrows when the input declares more than 10 choices;
/// otherwise `Value`, checked as a number for a `number`, with the declared default.
pub fn literal_question(decl: &InputDecl, unset: Unset) -> LiteralQuestion {
    // A choice the format refuses would fail the run once chosen, so the list leaves it out.
    let valid = decl
        .choices
        .iter()
        .filter(|choice| matches_format(decl.format, choice))
        .cloned();
    let listed: Vec<String> = match (decl.choices.is_empty(), decl.format) {
        (false, _) => valid.collect(),
        (true, InputFormat::Boolean) => vec!["true".to_owned(), "false".to_owned()],
        (true, _) => Vec::new(),
    };
    let hint = input_hint(decl);
    if decl.choices.is_empty() && listed.is_empty() {
        return LiteralQuestion {
            question: Question::Text {
                message: "Value".to_owned(),
                default: decl.default.clone(),
                initial: String::new(),
                check: match decl.format {
                    InputFormat::Number => TextCheck::Number,
                    _ => TextCheck::NotEmpty,
                },
            },
            values: Vec::new(),
            hint,
        };
    }
    let values: Vec<Option<String>> = (unset == Unset::Offered)
        .then_some(None)
        .into_iter()
        .chain(listed.into_iter().map(Some))
        .collect();
    let choices = values
        .iter()
        .map(|value| Choice {
            // Raw, as every prompter escapes a cell.
            cells: vec![value.clone().unwrap_or_else(|| LEAVE_UNSET.to_owned())],
        })
        .collect();
    LiteralQuestion {
        question: Question::Select {
            message: "Choose a value:".to_owned(),
            header: Vec::new(),
            choices,
            selection: if decl.choices.len() > LISTED_CHOICES {
                Selection::Narrowed
            } else {
                Selection::One
            },
            cuttable: vec![0],
            checked: vec![0],
            kept: 0,
        },
        values,
        hint,
    }
}

/// The refusal of `input` of `server`, whose declared choices its format all refuses, so no value
/// can be given; its `details.identity` holds the server's `rows`, as every problem about one
/// server does.
pub(crate) fn no_valid_choice(server: &ServerName, input: &str, rows: &[Row]) -> OpError {
    let message = format!(
        "MCP server \"{}\" cannot take input \"{}\": its format refuses every choice it declares",
        Untrusted(server.as_str()),
        Untrusted(input)
    );
    OpError::new(ErrorCode::PreflightFailed, message.clone()).with_issues(vec![Issue {
        code: IssueCode::InputInvalid,
        message,
        details: Some(json!({
            "server": server.as_str(),
            "input": input,
            "identity": shown_lines(rows, 0),
        })),
    }])
}

/// The value `answer` gives to `question`: a row's raw value, never its escaped or cut label, or
/// the line as typed; `None` for `Leave it unset` and for any other answer.
pub fn literal_value(question: &LiteralQuestion, answer: &Answer) -> Option<String> {
    match answer {
        Answer::Selected(indices) => indices
            .first()
            .and_then(|index| question.values.get(*index))
            .cloned()
            .flatten(),
        Answer::Text(text) => Some(text.clone()),
        _ => None,
    }
}

/// What `decl` says of its input, after its description and a semicolon when it has one: the
/// hint of [`LiteralQuestion`], which a secret input's questions carry too.
pub fn input_hint(decl: &InputDecl) -> String {
    let required = if decl.is_required {
        "required"
    } else {
        "optional"
    };
    let form = match decl.format {
        InputFormat::Number => Some("a number"),
        InputFormat::Filepath => Some("a path"),
        InputFormat::String | InputFormat::Boolean => None,
    };
    let flags = [Some(required), decl.is_secret.then_some("secret"), form]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
    match &decl.description {
        Some(description) => format!("{} · {flags}", Untrusted(description)),
        None => flags,
    }
}
