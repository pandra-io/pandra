use pandra_ops::{Answer, Choice, ConfirmDefault, Question, SecretAnswer, Selection, TextCheck};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};

use crate::style::{Coloring, Styles};
use crate::testing::key;
use crate::widgets::question::{Asked, Escape, QuestionBox, QuestionView, Reply};
use crate::widgets::typed::Typed;

mod cursor;
mod framing;
mod lists;
mod need;
mod zones;

/// A list of one choice with `rows`, asked with `message`.
fn list(message: &str, rows: &[&str]) -> Asked {
    Asked::Question(Question::Select {
        message: message.to_owned(),
        header: Vec::new(),
        choices: rows
            .iter()
            .map(|row| Choice {
                cells: vec![(*row).to_owned()],
            })
            .collect(),
        selection: Selection::One,
        cuttable: Vec::new(),
        checked: Vec::new(),
        kept: 0,
    })
}

/// A list of `rows` asked with `message`, whose last row leads to another question.
fn list_with_new(message: &str, rows: &[&str]) -> Asked {
    let mut asked = list(message, rows);
    if let Asked::Question(Question::Select { kept, .. }) = &mut asked {
        *kept = 1;
    }
    asked
}

/// A typed answer with `check`, asked with `message`.
fn text_field(message: &str, check: TextCheck) -> Asked {
    Asked::Question(Question::Text {
        message: message.to_owned(),
        default: None,
        initial: String::new(),
        check,
    })
}

/// The rows of `buffer` as text, each without its trailing spaces, with `>` in its first cell
/// where the selected row's bar starts it, so a test reads which row is selected, and a rule's
/// row read as `RULE`.
fn lines(buffer: &Buffer) -> Vec<String> {
    let area = buffer.area;
    crate::testing::lines(buffer)
        .into_iter()
        .zip(area.top()..area.bottom())
        .map(|(line, y)| {
            let first = &buffer[(area.left(), y)];
            if line.starts_with('┠') {
                "RULE".to_owned()
            } else if first.bg == Color::Blue || first.modifier.contains(Modifier::REVERSED) {
                format!(">{}", line.chars().skip(1).collect::<String>())
            } else {
                line
            }
        })
        .collect()
}

/// `questions` drawn at `area` of a terminal of `width` by `height`.
fn drawn(questions: &QuestionBox, (width, height): (u16, u16), area: Rect) -> Buffer {
    let styles = Styles::new(Coloring::On);
    crate::testing::render(width, height, |frame| questions.draw(frame, area, &styles))
}

/// `questions`'s lines on a terminal of 120 by 24.
fn shown(questions: &QuestionBox) -> Vec<String> {
    let mut shown = lines(&drawn(questions, (120, 24), Rect::new(0, 0, 120, 24)));
    while shown.last().is_some_and(String::is_empty) {
        shown.pop();
    }
    shown
}

/// `questions` in a pop-up titled `Fix notifier` on a terminal of `width` by `height`, placed as
/// the console places a sequence's: the pop-up's area, the area inside its border and padding,
/// and the terminal's buffer.
fn popup_drawn(questions: &QuestionBox, (width, height): (u16, u16)) -> (Rect, Rect, Buffer) {
    let styles = Styles::new(Coloring::On);
    let mut placed = None;
    let buffer = crate::testing::render(width, height, |frame| {
        placed = Some(crate::frame::popup(
            frame,
            &crate::text::Naming::from("Fix notifier"),
            |width| questions.height(width, &styles),
            Some(questions.placement()),
            &styles,
            |frame, inner| questions.draw(frame, inner, &styles),
        ));
    });
    let (area, inner) = placed.expect("the pop-up is drawn");
    (area, inner, buffer)
}

/// `questions` in a pop-up as [`popup_drawn`] draws it: the pop-up's area, and the rows inside
/// its border and padding, each without its trailing spaces, with `>` in the first cell of the
/// selected row's bar, and a rule's row read as `RULE`.
fn popup(questions: &QuestionBox, size: (u16, u16)) -> (Rect, Vec<String>) {
    let (area, inner, buffer) = popup_drawn(questions, size);
    let rows = (inner.top()..inner.bottom())
        .map(|y| {
            let text: String = (inner.left()..inner.right())
                .map(|x| buffer[(x, y)].symbol())
                .collect();
            let text = text.trim_end();
            if text.starts_with('─') {
                "RULE".to_owned()
            } else if buffer[(inner.left(), y)].bg == Color::Blue {
                format!(">{}", text.chars().skip(1).collect::<String>())
            } else {
                text.to_owned()
            }
        })
        .collect();
    (area, rows)
}

/// A box showing `asked`, at which Escape does what `escape` says.
fn asking(asked: Asked, escape: Escape) -> QuestionBox {
    let mut questions = QuestionBox::default();
    questions.ask(QuestionView::new(asked, escape));
    questions
}

/// Types `text` into `questions`, one key at a time; returns the reply of the last key.
fn typed(questions: &mut QuestionBox, text: &str) -> Option<Reply> {
    text.chars()
        .map(|c| questions.handle(key(KeyCode::Char(c))))
        .last()
        .flatten()
}

#[test]
fn a_list_draws_its_rows_and_the_cursor() {
    let mut questions = asking(
        list(
            "token\nHow do you want to provide it?",
            &["Use a saved secret", "Give its source"],
        ),
        Escape::Cancels,
    );
    assert!(questions.handle(key(KeyCode::Down)).is_none());
    assert_eq!(
        shown(&questions),
        [
            "◆ How do you want to provide it?",
            "│ token",
            "│   1. Use a saved secret",
            "> › 2. Give its source",
            "└",
        ]
    );
    let Some(Reply::Answer(answer)) = questions.handle(key(KeyCode::Enter)) else {
        panic!("Enter answers");
    };
    assert_eq!(answer, Answer::Selected(vec![1]));
}

#[test]
fn a_hidden_field_never_draws_what_is_typed() {
    const CANARY: &str = "zkx7";
    let mut questions = asking(Asked::Secret("Paste it".to_owned()), Escape::GoesBack);
    assert!(typed(&mut questions, CANARY).is_none());
    let while_typed = shown(&questions).concat();
    let reply = questions.handle(key(KeyCode::Enter));
    let after = shown(&questions);
    for c in CANARY.chars() {
        assert!(!while_typed.contains(c), "{c}: {while_typed}");
        assert!(!after.concat().contains(c), "{c}: {after:?}");
    }
    assert_eq!(after, ["◇ Paste it", "│ ********"]);
    let Some(Reply::Secret(SecretAnswer::Value(value))) = reply else {
        panic!("Enter answers with the value");
    };
    assert_eq!(value.expose(), CANARY);
}

#[test]
fn a_refused_text_shows_its_reason() {
    let mut questions = asking(
        text_field("Variable name", TextCheck::VariableName),
        Escape::Cancels,
    );
    typed(&mut questions, "1abc");
    assert!(questions.handle(key(KeyCode::Enter)).is_none(), "refused");
    assert_eq!(
        shown(&questions),
        [
            "◆ Variable name  required",
            "│ › 1abc",
            "│ \"1abc\" is not a variable name: use letters, digits, and _, not starting with a digit",
            "└",
        ]
    );
    questions.handle(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    typed(&mut questions, "ABC");
    let Some(Reply::Answer(answer)) = questions.handle(key(KeyCode::Enter)) else {
        panic!("the corrected text answers");
    };
    assert_eq!(answer, Answer::Text("ABC".to_owned()));
}

#[test]
fn escape_goes_back_in_a_sequence_and_cancels_alone() {
    let text = || text_field("Name", TextCheck::Any);
    let secret = || Asked::Secret("Value".to_owned());
    let rows: [(&str, Asked, Escape, &str); 4] = [
        ("a text in a sequence", text(), Escape::GoesBack, "back"),
        ("a text alone", text(), Escape::Cancels, "cancelled"),
        (
            "a hidden value in a sequence",
            secret(),
            Escape::GoesBack,
            "back",
        ),
        (
            "a hidden value alone",
            secret(),
            Escape::Cancels,
            "cancelled",
        ),
    ];
    for (row, asked, escape, expected) in rows {
        let mut questions = asking(asked, escape);
        let got = match questions.handle(key(KeyCode::Esc)) {
            Some(Reply::Answer(Answer::Back) | Reply::Secret(SecretAnswer::Back)) => "back",
            Some(Reply::Answer(Answer::Cancelled) | Reply::Secret(SecretAnswer::Cancelled)) => {
                "cancelled"
            }
            other => panic!("{row}: {other:?}"),
        };
        assert_eq!(got, expected, "{row}");
    }
}

#[test]
fn only_enter_answers_with_the_choice_selected() {
    let confirm = |default| {
        Asked::Question(Question::Confirm {
            message: "Keep it?".to_owned(),
            default,
        })
    };
    let (yes, no) = (ConfirmDefault::Yes, ConfirmDefault::No);
    let rows: [(&str, ConfirmDefault, &[KeyCode], Answer); 7] = [
        ("enter on a default no", no, &[], Answer::No),
        ("enter on a default yes", yes, &[], Answer::Yes),
        ("y", no, &[KeyCode::Char('y')], Answer::Yes),
        ("Y", no, &[KeyCode::Char('Y')], Answer::Yes),
        ("N", yes, &[KeyCode::Char('N')], Answer::No),
        ("left", no, &[KeyCode::Left], Answer::Yes),
        (
            "right after y, and another key",
            no,
            &[KeyCode::Char('y'), KeyCode::Right, KeyCode::Char('x')],
            Answer::No,
        ),
    ];
    for (row, default, before, expected) in rows {
        let mut questions = asking(confirm(default), Escape::Cancels);
        for &pressed in before {
            assert!(
                questions.handle(key(pressed)).is_none(),
                "{row}: {pressed:?} answered"
            );
        }
        match questions.handle(key(KeyCode::Enter)) {
            Some(Reply::Answer(answer)) => assert_eq!(answer, expected, "{row}"),
            other => panic!("{row}: {other:?}"),
        }
    }
}

#[test]
fn the_widget_draws_only_inside_its_area() {
    let long = "x".repeat(120);
    let rows: Vec<&str> = (0..20).map(|_| long.as_str()).collect();
    let questions = asking(
        list(&format!("{long}\n{long}\n{long}"), &rows),
        Escape::Cancels,
    );
    let area = Rect::new(10, 10, 40, 6);
    let buffer = drawn(&questions, (80, 24), area);
    // Only a rule's ends reach past the area, into the two columns a pop-up's padding and border
    // take on each side.
    let beside = Rect::new(area.x - 2, area.y, area.width + 4, area.height);
    for y in 0..24 {
        for x in 0..80 {
            let inside = beside.contains(ratatui::layout::Position::new(x, y));
            let symbol = buffer[(x, y)].symbol();
            assert!(
                inside || symbol == " ",
                "({x}, {y}) outside the area holds {symbol:?}"
            );
        }
    }
    // The question, cut at the area's edge, and the cursor's row stay in sight.
    assert_eq!(
        buffer[(49, 12)].symbol(),
        "x",
        "the area is drawn to its edge"
    );
}

#[test]
fn choice_cells_are_escaped() {
    let questions = asking(list("Which?", &["\u{1b}[31mred"]), Escape::Cancels);
    let shown = shown(&questions).join("\n");
    assert!(shown.contains(r"\u{1b}[31mred"), "{shown}");
    assert!(!shown.contains('\u{1b}'), "{shown:?}");
}

/// A list of `selection` with `rows`, asked with `message`.
fn list_of(selection: Selection, rows: &[&str]) -> Asked {
    let Asked::Question(Question::Select {
        message,
        header,
        choices,
        cuttable,
        checked,
        ..
    }) = list("Which?", rows)
    else {
        unreachable!("a list");
    };
    Asked::Question(Question::Select {
        message,
        header,
        choices,
        selection,
        cuttable,
        checked,
        kept: 0,
    })
}

#[test]
fn a_narrowed_list_keeps_the_rows_with_every_word() {
    let mut questions = asking(
        list_of(
            Selection::Narrowed,
            &["slack-mcp", "github-mcp", "slack-bot"],
        ),
        Escape::Cancels,
    );
    // `j`, `k`, and `q` are text in a list that typing narrows.
    typed(&mut questions, "MCP slack");
    assert_eq!(
        shown(&questions),
        ["◆ Which?", "│ / MCP slack", "> › slack-mcp", "└"]
    );
    let Some(Reply::Answer(answer)) = questions.handle(key(KeyCode::Enter)) else {
        panic!("Enter answers");
    };
    assert_eq!(answer, Answer::Selected(vec![0]));
}

#[test]
fn space_toggles_rows_of_several_choices() {
    let mut questions = asking(list_of(Selection::Many, &["a", "b", "c"]), Escape::Cancels);
    questions.handle(key(KeyCode::Char(' ')));
    questions.handle(key(KeyCode::Down));
    questions.handle(key(KeyCode::Down));
    questions.handle(key(KeyCode::Char(' ')));
    assert_eq!(
        shown(&questions),
        [
            "◆ Which?",
            "│   1. [x] a",
            "│   2. [ ] b",
            "> › 3. [x] c",
            "└"
        ]
    );
    let Some(Reply::Answer(answer)) = questions.handle(key(KeyCode::Enter)) else {
        panic!("Enter confirms");
    };
    assert_eq!(answer, Answer::Selected(vec![0, 2]));
}

/// A field asked with `default`, whose check is `check`.
fn defaulted(default: Option<&str>, check: TextCheck) -> QuestionBox {
    asking(
        Asked::Question(Question::Text {
            message: "Target name".to_owned(),
            default: default.map(str::to_owned),
            initial: String::new(),
            check,
        }),
        Escape::Cancels,
    )
}

/// Ctrl-U, which clears a field.
fn clear() -> KeyEvent {
    KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL)
}

#[test]
fn a_default_is_text_in_the_field() {
    let mut questions = defaulted(Some("claude-code"), TextCheck::Any);
    assert_eq!(
        shown(&questions),
        ["◆ Target name  required", "│ › claude-code", "└"]
    );
    // The default is the field's text, in the answer's style, never a dim placeholder.
    let buffer = drawn(&questions, (120, 24), Rect::new(0, 0, 120, 24));
    assert_eq!(
        buffer[(4, 1)].modifier,
        Modifier::BOLD,
        "{:?}",
        buffer[(4, 1)]
    );
    let answered = questions.handle(key(KeyCode::Enter));
    assert!(
        matches!(&answered, Some(Reply::Answer(Answer::Text(text))) if text == "claude-code"),
        "{answered:?}"
    );

    let mut questions = defaulted(Some("claude-code"), TextCheck::Any);
    questions.handle(clear());
    assert!(questions.handle(key(KeyCode::Enter)).is_none(), "refused");
    assert_eq!(
        shown(&questions),
        ["◆ Target name  required", "│ ›", "│ Type a value", "└"]
    );
    let answered = typed(&mut questions, "x").or_else(|| questions.handle(key(KeyCode::Enter)));
    assert!(
        matches!(&answered, Some(Reply::Answer(Answer::Text(text))) if text == "x"),
        "{answered:?}"
    );
}

#[test]
fn an_empty_field_without_a_default_reaches_its_check() {
    let mut questions = defaulted(None, TextCheck::Any);
    let answered = questions.handle(key(KeyCode::Enter));
    assert!(
        matches!(&answered, Some(Reply::Answer(Answer::Text(text))) if text.is_empty()),
        "{answered:?}"
    );
}

#[test]
fn a_hidden_field_shows_a_star_per_character() {
    let mut questions = asking(Asked::Secret("Paste it".to_owned()), Escape::GoesBack);
    typed(&mut questions, "aéc");
    assert_eq!(
        shown(&questions),
        ["◆ Paste it (hidden)  required", "│ › ***", "└"]
    );
    questions.paste("vwxyz");
    assert_eq!(
        shown(&questions),
        ["◆ Paste it (hidden)  required", "│ › ********", "└"]
    );
}

#[test]
fn a_wrapped_line_keeps_each_grapheme_whole() {
    let questions = asking(
        text_field("abcdefghijklmnopqrst👍🏽f", TextCheck::Any),
        Escape::Cancels,
    );
    // The mark and 20 letters leave the emoji 2 of the 24 columns; a wide grapheme's second cell
    // reads as a space.
    let shown = lines(&drawn(&questions, (24, 24), Rect::new(0, 0, 24, 24)));
    assert_eq!(shown[..2], ["◆ abcdefghijklmnopqrst👍🏽", "│ f  optional"]);
}

#[test]
fn going_back_takes_the_answered_line_away() {
    let mut questions = QuestionBox::default();
    questions.ask(QuestionView::new(
        list(
            "token\nHow do you want to provide it?",
            &["Give its source"],
        ),
        Escape::GoesBack,
    ));
    questions.handle(key(KeyCode::Enter));
    questions.ask(QuestionView::new(
        text_field("token\nVariable name", TextCheck::Any),
        Escape::GoesBack,
    ));
    questions.handle(key(KeyCode::Esc));
    assert_eq!(shown(&questions), Vec::<String>::new());
}

#[test]
fn ctrl_d_cancels() {
    let ctrl_d = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
    let rows = [
        ("a field", text_field("Name", TextCheck::Any)),
        ("a hidden value", Asked::Secret("Value".to_owned())),
        (
            "a narrowed list",
            list_of(Selection::Narrowed, &["d-one", "two"]),
        ),
    ];
    for (row, asked) in rows {
        let mut questions = asking(asked, Escape::GoesBack);
        let cancelled = matches!(
            questions.handle(ctrl_d),
            Some(Reply::Answer(Answer::Cancelled) | Reply::Secret(SecretAnswer::Cancelled))
        );
        assert!(cancelled, "{row}");
    }
}

#[test]
fn a_cursor_row_taller_than_the_box_keeps_its_mark() {
    let long = format!("long {}", "x".repeat(400));
    let mut questions = asking(list("Which?", &["short", &long]), Escape::Cancels);
    questions.handle(key(KeyCode::Down));
    let area = Rect::new(0, 0, 40, 4);
    let shown = lines(&drawn(&questions, (40, 4), area));
    assert!(
        shown.iter().any(|line| line.starts_with("> › 2. long ")),
        "{shown:?}"
    );
}

#[test]
fn a_long_field_keeps_its_end_in_view() {
    let mut questions = asking(text_field("Name", TextCheck::Any), Escape::Cancels);
    questions.paste(&format!("{}END", "x".repeat(187)));
    let area = Rect::new(0, 0, 40, 4);
    let shown = lines(&drawn(&questions, (40, 4), area)).join("\n");
    assert!(shown.contains("END"), "{shown}");
}

#[test]
fn a_refusal_taller_than_its_room_leaves_the_field_and_its_reason_in_sight() {
    let mut questions = asking(text_field("ARN", TextCheck::AwsSecretArn), Escape::Cancels);
    questions.paste(&format!("{}END", "x".repeat(100)));
    assert!(questions.handle(key(KeyCode::Enter)).is_none(), "refused");
    // The field takes three rows and its refusal four, in a box of four rows: the field keeps its
    // rows, and the refusal its last row, which ends the reason.
    let area = Rect::new(0, 0, 40, 4);
    let shown = lines(&drawn(&questions, (40, 4), area));
    let field = "│ › xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx";
    let more = "│   xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx";
    let end = "│   xxxxxxxxxxxxxxxxxxxxxxxxxxxxEND";
    assert_eq!(shown, [field, more, end, "│ (arn:aws:secretsmanager:...)"]);
}

#[test]
fn moving_up_a_long_picker_keeps_its_view() {
    let rows: Vec<String> = (0..20).map(|row| format!("row {row:02}")).collect();
    let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
    let mut questions = asking(list("Which?", &rows), Escape::Cancels);
    let area = Rect::new(0, 0, 40, 5);
    for _ in 0..10 {
        questions.handle(key(KeyCode::Down));
        drawn(&questions, (40, 24), area);
    }
    questions.handle(key(KeyCode::Up));
    let shown = lines(&drawn(&questions, (40, 24), area));
    assert_eq!(
        shown[..5],
        [
            "◆ Which?",
            "│    9. row 08",
            "> › 10. row 09",
            "│   11. row 10",
            "└",
        ]
    );
}

#[test]
fn a_wrapped_line_goes_on_under_its_own_text_between_words() {
    let mut questions = asking(
        list(
            "Agent\nWhich target runs 127.0.0.1:33673/acme/plain?",
            &["+ New target"],
        ),
        Escape::GoesBack,
    );
    questions.handle(key(KeyCode::Enter));
    questions.ask(QuestionView::new(
        list(
            "Agent\nWhich harness does it use?",
            &[
                "claude-code",
                "anthropic gateway (ANTHROPIC_AUTH_TOKEN, ANTHROPIC_BASE_URL)",
            ],
        ),
        Escape::GoesBack,
    ));
    questions.handle(key(KeyCode::Down));
    let shown = lines(&drawn(&questions, (50, 24), Rect::new(0, 0, 50, 12)));
    assert_eq!(
        shown[..9],
        [
            "◇ Which target runs 127.0.0.1:33673/acme/plain?",
            "│ + New target",
            "◆ Which harness does it use?",
            "│ Agent",
            "│   1. claude-code",
            "> › 2. anthropic gateway (ANTHROPIC_AUTH_TOKEN,",
            ">      ANTHROPIC_BASE_URL)",
            "└",
            "",
        ]
    );
}

#[test]
fn an_answer_stays_beside_a_wrapped_question_where_it_fits() {
    let mut questions = asking(
        list("Agent\nWhich target runs ghcr.io/acme/plain?", &["new"]),
        Escape::GoesBack,
    );
    questions.handle(key(KeyCode::Enter));
    let shown = lines(&drawn(&questions, (30, 24), Rect::new(0, 0, 30, 6)));
    assert_eq!(
        shown[..3],
        ["◇ Which target runs", "│ ghcr.io/acme/plain?", "│ new"]
    );
}

#[test]
fn a_choice_that_starts_with_many_spaces_wraps_from_the_boxs_edge() {
    // Under its own text, the choice would leave no room for a single cell.
    let choice = format!("{}{}", " ".repeat(100), "x".repeat(100));
    let questions = asking(list("Which?", &["a", &choice]), Escape::Cancels);
    let shown = lines(&drawn(&questions, (80, 24), Rect::new(0, 0, 80, 12)));
    let xs = shown.join("\n").matches('x').count();
    assert_eq!(xs, 100, "every x is drawn: {shown:#?}");
}

#[test]
fn a_wrapped_choice_goes_on_under_its_box() {
    let mut questions = asking(
        list_of(
            Selection::Many,
            &[
                "anthropic gateway (ANTHROPIC_AUTH_TOKEN, ANTHROPIC_BASE_URL)",
                "openai gateway (OPENAI_API_KEY, OPENAI_BASE_URL)",
            ],
        ),
        Escape::Cancels,
    );
    questions.handle(key(KeyCode::Char(' ')));
    questions.handle(key(KeyCode::Down));
    let shown = lines(&drawn(&questions, (50, 24), Rect::new(0, 0, 50, 8)));
    assert_eq!(
        shown[..7],
        [
            "◆ Which?",
            "│   1. [x] anthropic gateway",
            "│          (ANTHROPIC_AUTH_TOKEN,",
            "│          ANTHROPIC_BASE_URL)",
            "> › 2. [ ] openai gateway (OPENAI_API_KEY,",
            ">          OPENAI_BASE_URL)",
            "└",
        ]
    );
}

#[test]
fn a_word_after_a_long_run_of_spaces_stays_whole() {
    let choice = "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx   example";
    let questions = asking(list("Which?", &["a", choice]), Escape::Cancels);
    let shown = lines(&drawn(&questions, (30, 24), Rect::new(0, 0, 30, 8)));
    assert_eq!(
        shown[2..5],
        [
            "│   2. xxxxxxxxxxxxxxxxxxxxxxx",
            "│      xxxxxxxxxxxxxxxxxxxxxxx",
            "│      x   example",
        ]
    );
}

#[test]
fn slash_narrows_a_list_and_keeps_new() {
    let mut questions = asking(
        list_with_new("Secret", &["alpha", "beta", "+ New secret"]),
        Escape::GoesBack,
    );
    questions.handle(key(KeyCode::Char('/')));
    for c in "al".chars() {
        questions.handle(key(KeyCode::Char(c)));
    }
    let rows = |questions: &QuestionBox| -> Vec<String> {
        shown(questions)
            .iter()
            .skip(1)
            .map(|line| line.trim_start_matches(['>', '│', ' ']).to_owned())
            .collect()
    };
    assert_eq!(rows(&questions), ["› 1. alpha", "2. + New secret", "└"]);
    assert_eq!(
        questions
            .current()
            .and_then(QuestionView::filter)
            .map(Typed::text),
        Some("al")
    );
    // Escape clears the filter before it goes back.
    assert!(questions.handle(key(KeyCode::Esc)).is_none());
    assert_eq!(
        rows(&questions),
        ["› 1. alpha", "2. beta", "3. + New secret", "└"]
    );
}

#[test]
fn an_empty_filter_kept_with_enter_is_none() {
    let mut questions = asking(list("Secret", &["alpha", "beta"]), Escape::GoesBack);
    questions.handle(key(KeyCode::Char('/')));
    questions.handle(key(KeyCode::Enter));
    assert_eq!(
        questions
            .current()
            .and_then(QuestionView::filter)
            .map(Typed::text),
        None
    );
    // So the next Escape goes back at once.
    assert!(questions.handle(key(KeyCode::Esc)).is_some());
}

#[test]
fn clearing_a_list_filter_keeps_the_row_it_selected() {
    // The words typed after `/`, and whether Enter keeps them before ↓ moves and Escape clears.
    let cleared = |typed: &str, kept: bool| {
        let mut questions = asking(
            list_with_new("Secret", &["alpha", "beta", "gamma", "+ New secret"]),
            Escape::GoesBack,
        );
        questions.handle(key(KeyCode::Char('/')));
        for c in typed.chars() {
            questions.handle(key(KeyCode::Char(c)));
        }
        if kept {
            questions.handle(key(KeyCode::Enter));
            questions.handle(key(KeyCode::Down));
        }
        assert!(questions.handle(key(KeyCode::Esc)).is_none(), "{typed}");
        shown(&questions)
            .into_iter()
            .find(|line| line.starts_with("> "))
    };
    let rows = [
        // `ga` keeps `gamma` and the new row, which ↓ selects.
        ("a kept filter", cleared("ga", true), "> › 4. + New secret"),
        ("a filter being typed", cleared("ga", false), "> › 3. gamma"),
    ];
    for (row, selected, want) in rows {
        assert_eq!(selected.as_deref(), Some(want), "{row}");
    }
}

#[test]
fn a_kept_list_filter_reads_as_a_panels() {
    let mut questions = asking(list("Which values?", &["alpha", "beta"]), Escape::Cancels);
    questions.handle(key(KeyCode::Char('/')));
    typed(&mut questions, "zz");
    questions.handle(key(KeyCode::Enter));
    let view = questions.current().expect("the question");
    // Kept, not typed: the bottom line starts with it and goes on with the question's keys.
    assert_eq!(
        (view.filter().map(Typed::text), view.kept_filter()),
        (None, Some("zz"))
    );
    let keys: Vec<&str> = view.keys().iter().map(|hint| hint.key).collect();
    assert_eq!(
        keys,
        ["↑↓", "pgup/pgdn", "enter", "q"],
        "Escape clears the filter"
    );
    assert_eq!(shown(&questions)[1..], ["│ No matches.", "└"]);
}

#[test]
fn a_lists_states_start_at_one_column() {
    let choices = [["review", "claude-code"], ["work-gateway", "codex"]];
    let questions = asking(
        Asked::Question(Question::Select {
            message: "Target".to_owned(),
            header: Vec::new(),
            choices: choices
                .iter()
                .map(|cells| Choice {
                    cells: cells.map(str::to_owned).to_vec(),
                })
                .chain([Choice {
                    cells: vec!["+ New target".to_owned()],
                }])
                .collect(),
            selection: Selection::One,
            cuttable: vec![0],
            checked: Vec::new(),
            kept: 0,
        }),
        Escape::GoesBack,
    );
    assert_eq!(
        shown(&questions)[1..],
        [
            "> › 1. review        claude-code",
            "│   2. work-gateway  codex",
            "│   3. + New target",
            "└",
        ]
    );
}

#[test]
fn a_long_name_is_cut_so_the_states_keep_their_column() {
    let long = "a-target-name-much-longer-than-the-box-is-wide-at-sixty-columns";
    let questions = asking(
        Asked::Question(Question::Select {
            message: "Target".to_owned(),
            header: Vec::new(),
            choices: [[long, "claude-code"], ["work", "codex"]]
                .iter()
                .map(|cells| Choice {
                    cells: cells.map(str::to_owned).to_vec(),
                })
                .collect(),
            selection: Selection::One,
            cuttable: vec![0],
            checked: Vec::new(),
            kept: 0,
        }),
        Escape::GoesBack,
    );
    let shown = lines(&drawn(&questions, (54, 24), Rect::new(0, 0, 54, 6)));
    assert_eq!(
        shown[1..3],
        [
            "> › 1. a-target-name-much-longer-than-th…  claude-code",
            "│   2. work                                codex",
        ]
    );
}

#[test]
fn a_field_is_edited_at_the_cursor() {
    let mut questions = asking(text_field("Reference", TextCheck::Any), Escape::Cancels);
    typed(&mut questions, "ghcr.io/acme/x");
    questions.handle(key(KeyCode::Left));
    typed(&mut questions, "y");
    let Some(Reply::Answer(answer)) = questions.handle(key(KeyCode::Enter)) else {
        panic!("Enter answers");
    };
    assert_eq!(answer, Answer::Text("ghcr.io/acme/yx".to_owned()));
}

#[test]
fn a_hidden_field_is_edited_at_the_cursor() {
    let mut questions = asking(Asked::Secret("Paste it".to_owned()), Escape::Cancels);
    typed(&mut questions, "ac");
    questions.handle(key(KeyCode::Left));
    typed(&mut questions, "b");
    let Some(Reply::Secret(SecretAnswer::Value(value))) = questions.handle(key(KeyCode::Enter))
    else {
        panic!("Enter answers with the value");
    };
    assert_eq!(value.expose(), "abc");
}

#[test]
fn arrows_edit_the_words_of_a_narrowed_list() {
    // The words typed, or pasted.
    type Words = fn(&mut QuestionBox);
    let narrowed = || {
        asking(
            list_of(Selection::Narrowed, &["alpha", "beta", "albeta"]),
            Escape::Cancels,
        )
    };
    // `bet` keeps `beta` and `albeta`, ↓ selects `albeta`, and ← keeps it selected.
    let mut questions = narrowed();
    typed(&mut questions, "bet");
    questions.handle(key(KeyCode::Down));
    questions.handle(key(KeyCode::Left));
    let reply = questions.handle(key(KeyCode::Enter));
    assert!(
        matches!(reply, Some(Reply::Answer(Answer::Selected(ref rows))) if rows == &[2]),
        "{reply:?}"
    );
    // Home moves to the start of the words, so `al`, typed or pasted, makes `albet`, which keeps
    // `albeta` alone.
    let rows: [(&str, Words); 2] = [
        ("typed", |questions| {
            typed(questions, "al");
        }),
        ("pasted", |questions| questions.paste("al")),
    ];
    for (row, words) in rows {
        let mut questions = narrowed();
        typed(&mut questions, "bet");
        questions.handle(key(KeyCode::Home));
        words(&mut questions);
        let reply = questions.handle(key(KeyCode::Enter));
        assert!(
            matches!(reply, Some(Reply::Answer(Answer::Selected(ref rows))) if rows == &[2]),
            "{row}: {reply:?}"
        );
    }
}

#[test]
fn a_list_filter_is_edited_at_the_cursor() {
    // The last `a` typed, or pasted.
    type Last = fn(&mut QuestionBox);
    let rows: [(&str, Last); 2] = [
        ("typed", |questions| {
            typed(questions, "a");
        }),
        ("pasted", |questions| questions.paste("a")),
    ];
    for (row, last) in rows {
        let mut questions = asking(
            list("Secret", &["alpha", "beta", "gamma"]),
            Escape::GoesBack,
        );
        questions.handle(key(KeyCode::Char('/')));
        typed(&mut questions, "gmma");
        questions.handle(key(KeyCode::Home));
        questions.handle(key(KeyCode::Right));
        last(&mut questions);
        assert_eq!(
            questions
                .current()
                .and_then(QuestionView::filter)
                .map(Typed::text),
            Some("gamma"),
            "{row}"
        );
        let shown: Vec<String> = shown(&questions)
            .iter()
            .skip(1)
            .map(|line| line.trim_start_matches(['>', '│', ' ']).to_owned())
            .collect();
        assert_eq!(shown, ["› 1. gamma", "└"], "{row}");
    }
}
