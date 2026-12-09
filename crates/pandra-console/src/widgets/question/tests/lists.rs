//! A list numbered under its question, and the digits that choose its rows.

use pandra_ops::{Answer, Selection, TextCheck};
use ratatui::crossterm::event::KeyCode;
use ratatui::style::{Color, Modifier};

use super::{Asked, Escape, QuestionBox, Reply, asking, list_of, text_field};
use crate::style::{Coloring, Styles};
use crate::testing::{key, render};

/// The text of each row of `questions` drawn with `coloring` at 80 by 24, without trailing
/// spaces or the empty rows at its end, and whether each cell of the first row is cyan and bold.
fn plain_rows(questions: &QuestionBox, coloring: Coloring) -> (Vec<String>, Vec<bool>) {
    let styles = Styles::new(coloring);
    let buffer = render(80, 24, |frame| {
        questions.draw(frame, frame.area(), &styles);
    });
    let mut rows = crate::testing::lines(&buffer);
    while rows.last().is_some_and(String::is_empty) {
        rows.pop();
    }
    // The question's own cells, before the dim mark of a field's need.
    let first = rows
        .first()
        .and_then(|row| row.split("  ").next())
        .map_or(0, |question| question.chars().count());
    let cyan = (0..first)
        .map(|x| {
            let cell = &buffer[(u16::try_from(x).expect("a column"), 0)];
            cell.fg == Color::Cyan && cell.modifier.contains(Modifier::BOLD)
        })
        .collect();
    (rows, cyan)
}

#[test]
fn a_list_is_numbered_under_its_question() {
    let ten: Vec<String> = (1..=10).map(|row| format!("r{row}")).collect();
    let ten: Vec<&str> = ten.iter().map(String::as_str).collect();
    let rows: [(&str, Asked, Coloring, &[&str]); 6] = [
        (
            "a list of one choice",
            list_of(Selection::One, &["A", "B", "C"]),
            Coloring::On,
            &["◆ Which?", "│ › 1. A", "│   2. B", "│   3. C", "└"],
        ),
        (
            "ten rows, the numbers right-aligned",
            list_of(Selection::One, &ten),
            Coloring::On,
            &[
                "◆ Which?",
                "│ ›  1. r1",
                "│    2. r2",
                "│    3. r3",
                "│    4. r4",
                "│    5. r5",
                "│    6. r6",
                "│    7. r7",
                "│    8. r8",
                "│    9. r9",
                "│   10. r10",
                "└",
            ],
        ),
        (
            "a list of several choices",
            list_of(Selection::Many, &["A", "B"]),
            Coloring::On,
            &["◆ Which?", "│ › 1. [ ] A", "│   2. [ ] B", "└"],
        ),
        (
            "a list that typing narrows",
            list_of(Selection::Narrowed, &["A", "B"]),
            Coloring::On,
            &["◆ Which?", "│ /", "│ › A", "│   B", "└"],
        ),
        (
            "a text field",
            text_field("Secret name", TextCheck::Any),
            Coloring::On,
            &["◆ Secret name  optional", "│ › unset", "└"],
        ),
        (
            "a list with color off",
            list_of(Selection::One, &["A", "B", "C"]),
            Coloring::Off,
            &["◆ Which?", "│ › 1. A", "│   2. B", "│   3. C", "└"],
        ),
    ];
    for (row, asked, coloring, want) in rows {
        let (shown, cyan) = plain_rows(&asking(asked, Escape::Cancels), coloring);
        assert_eq!(shown, want, "{row}");
        let question = coloring == Coloring::On;
        assert!(
            cyan.iter().all(|&cell| cell == question),
            "{row}: the question's cells cyan and bold: {cyan:?}"
        );
    }
}

/// A row of [`digits_choose_a_numbered_row`]: its name, the list, the keys, the rows the last key
/// chose, and a row drawn after a key that chose none.
type Case<'a> = (
    &'a str,
    Selection,
    &'a [KeyCode],
    Option<Vec<usize>>,
    &'a str,
);

#[test]
fn digits_choose_a_numbered_row() {
    /// Types `keys` into a list of `selection` with three rows; the reply of the last key, and
    /// the rows drawn.
    fn typed_into(selection: Selection, keys: &[KeyCode]) -> (Option<Reply>, Vec<String>) {
        let mut questions = asking(
            list_of(selection, &["apple", "berry", "cherry"]),
            Escape::Cancels,
        );
        let reply = keys
            .iter()
            .map(|&code| questions.handle(key(code)))
            .last()
            .flatten();
        (reply, plain_rows(&questions, Coloring::Off).0)
    }
    let chosen = |reply: Option<Reply>| match reply {
        Some(Reply::Answer(Answer::Selected(rows))) => Some(rows),
        Some(other) => panic!("not a choice: {other:?}"),
        None => None,
    };
    let rows: [Case<'_>; 6] = [
        (
            "2 in a list of one choice",
            Selection::One,
            &[KeyCode::Char('2')],
            Some(vec![1]),
            "",
        ),
        (
            "2 in a list of several choices toggles its row",
            Selection::Many,
            &[KeyCode::Char('2')],
            None,
            "│   2. [x] berry",
        ),
        (
            "4 past the rows",
            Selection::One,
            &[KeyCode::Char('4')],
            None,
            "│ › 1. apple",
        ),
        (
            "2 in a list that typing narrows is text",
            Selection::Narrowed,
            &[KeyCode::Char('2')],
            None,
            "│ / 2",
        ),
        (
            "2 while a filter is typed is one of its words",
            Selection::One,
            &[KeyCode::Char('/'), KeyCode::Char('2')],
            None,
            "│ No matches.",
        ),
        (
            "1 after a kept filter chooses the first row shown",
            Selection::One,
            &[
                KeyCode::Char('/'),
                KeyCode::Char('r'),
                KeyCode::Char('r'),
                KeyCode::Enter,
                KeyCode::Char('1'),
            ],
            Some(vec![1]),
            "",
        ),
    ];
    for (row, selection, keys, want, line) in rows {
        let (reply, shown) = typed_into(selection, keys);
        assert_eq!(chosen(reply), want, "{row}");
        if want.is_none() {
            assert!(shown.iter().any(|shown| shown == line), "{row}: {shown:#?}");
        }
    }
}

#[test]
fn a_picker_row_dims_the_cells_after_its_name() {
    use pandra_ops::{Choice, Question};
    let questions = asking(
        Asked::Question(Question::Select {
            message: "Target".to_owned(),
            header: Vec::new(),
            choices: vec![Choice {
                cells: ["work", "claude-code", "opus"].map(str::to_owned).to_vec(),
            }],
            selection: Selection::One,
            cuttable: Vec::new(),
            checked: Vec::new(),
            kept: 0,
        }),
        Escape::GoesBack,
    );
    let styles = Styles::new(Coloring::On);
    let buffer = render(80, 24, |frame| {
        questions.draw(frame, frame.area(), &styles);
    });
    let rows = crate::testing::lines(&buffer);
    let y = rows
        .iter()
        .position(|row| row.contains("claude-code"))
        .unwrap_or_else(|| panic!("no row: {rows:#?}"));
    let dim = |word: &str| {
        let x = rows[y][..rows[y].find(word).expect("the word")]
            .chars()
            .count();
        buffer[(u16::try_from(x).expect("x"), u16::try_from(y).expect("y"))]
            .modifier
            .contains(Modifier::DIM)
    };
    assert_eq!(
        [dim("work"), dim("claude-code"), dim("opus")],
        [false, true, true]
    );
}

#[test]
fn a_filter_keeps_only_the_marked_row() {
    use pandra_ops::{Choice, Question};
    let mut questions = asking(
        Asked::Question(Question::Select {
            message: "Secret".to_owned(),
            header: Vec::new(),
            choices: ["+ fast", "slow", "+ New secret"]
                .iter()
                .map(|cell| Choice {
                    cells: vec![(*cell).to_owned()],
                })
                .collect(),
            selection: Selection::One,
            cuttable: Vec::new(),
            checked: Vec::new(),
            kept: 1,
        }),
        Escape::Cancels,
    );
    for c in ['/', 'z', 'z'] {
        questions.handle(crate::testing::key(KeyCode::Char(c)));
    }
    let (rows, _) = plain_rows(&questions, Coloring::On);
    assert_eq!(rows, ["◆ Secret", "│ › 1. + New secret", "└"]);
}
