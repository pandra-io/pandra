//! Whether a typed field says it needs an answer, and what an empty optional one shows.

use pandra_ops::{Answer, ConfirmDefault, Framing, Question, TextCheck};
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::Rect;
use ratatui::style::Modifier;

use super::{asking, drawn, list, shown, typed};
use crate::testing::key;
use crate::widgets::question::{Asked, Escape, QuestionBox, QuestionView, Reply};

/// A typed answer with `default` and `check`, asked with `message`.
fn text_with(message: &str, default: Option<&str>, check: TextCheck) -> Asked {
    Asked::Question(Question::Text {
        message: message.to_owned(),
        default: default.map(str::to_owned),
        initial: String::new(),
        check,
    })
}

#[test]
fn a_field_says_whether_it_needs_an_answer() {
    // Each row: what is asked, then the question's row and the row under it.
    let rows = [
        (
            "not_empty",
            text_with("Base URL", None, TextCheck::NotEmpty),
            ["◆ Base URL  required", "│ ›"],
        ),
        (
            "with_default",
            text_with("Target name", Some("opus"), TextCheck::Any),
            ["◆ Target name  required", "│ › opus"],
        ),
        (
            "optional",
            text_with("Provider", None, TextCheck::Any),
            ["◆ Provider  optional", "│ › unset"],
        ),
        (
            "hidden",
            Asked::Secret("Value".to_owned()),
            ["◆ Value (hidden)  required", "│ ›"],
        ),
        (
            "list",
            list("Effort", &["low", "high"]),
            ["◆ Effort", "> › 1. low"],
        ),
        (
            "confirm",
            Asked::Question(Question::Confirm {
                message: "Allow it?".to_owned(),
                default: ConfirmDefault::No,
            }),
            ["◆ Allow it?", "│ ○ Yes    ● No"],
        ),
    ];
    for (label, asked, expected) in rows {
        let questions = asking(asked, Escape::GoesBack);
        let shown = shown(&questions);
        assert_eq!(shown[..2], expected, "{label}: {shown:#?}");
        // The mark and the placeholder are dim; the question is not.
        let buffer = drawn(&questions, (120, 24), Rect::new(0, 0, 120, 24));
        let dim = |x: u16, y: u16| buffer[(x, y)].modifier.contains(Modifier::DIM);
        if let Some(mark) = expected[0].rfind("  ") {
            let mark = u16::try_from(expected[0][..mark].chars().count() + 2).expect("a column");
            assert!(dim(mark, 0) && !dim(2, 0), "{label}: the mark is dim");
        }
    }
    let questions = asking(
        text_with("Provider", None, TextCheck::Any),
        Escape::GoesBack,
    );
    let buffer = drawn(&questions, (120, 24), Rect::new(0, 0, 120, 24));
    assert!(
        buffer[(4, 1)].modifier.contains(Modifier::DIM),
        "the placeholder is dim: {:?}",
        buffer[(4, 1)]
    );
}

#[test]
fn the_placeholder_goes_when_a_character_is_typed() {
    let mut questions = asking(
        text_with("Provider", None, TextCheck::Any),
        Escape::GoesBack,
    );
    typed(&mut questions, "a");
    assert_eq!(shown(&questions)[1], "│ › a");
    questions.handle(key(KeyCode::Backspace));
    assert_eq!(shown(&questions)[1], "│ › unset");
    let answered = questions.handle(key(KeyCode::Enter));
    assert!(
        matches!(&answered, Some(Reply::Answer(Answer::Text(text))) if text.is_empty()),
        "{answered:?}"
    );
}

#[test]
fn an_operations_placeholder_says_what_empty_means() {
    let mut questions = QuestionBox::default();
    questions.ask(
        QuestionView::new(text_with("Value", None, TextCheck::Any), Escape::GoesBack).framed(Some(
            Framing {
                part: None,
                item: None,
                question: "Value".to_owned(),
                refused: None,
                allowance: None,
                placeholder: Some("keep it".to_owned()),
            },
        )),
    );
    assert_eq!(shown(&questions)[..2], ["◆ Value  optional", "│ › keep it"]);
}
