//! The question pop-up as the app draws it: a yes or no question set apart from what answers it, in
//! every pop-up that asks one, the rows a question shows scrolled, and the place a sequence keeps.

use ratatui::style::{Color, Modifier};

use super::{allow_it, asking};
use crate::style::Coloring;
use crate::testing::{ProbeLog, drawn, lines, wait_until};

#[test]
fn a_yes_or_no_question_is_set_apart() {
    use crate::screens::approval::ApprovalScreen;
    use crate::screens::confirm::ConfirmScreen;
    use crate::screens::save::SaveScreen;

    const SLACK: &str = "\n[mcp-servers.slack]\nurl = \"https://mcp.slack.com/mcp\"\nheaders.X-Tenant = \"{tenant}\"\n\n[mcp-servers.slack.inputs.tenant]\nrequired = true\n";
    let sandbox = crate::testing::notifier(SLACK);
    sandbox.config("[mcp.cfg]\ninputs.tenant = \"T0123\"\n");
    let notifier = sandbox.root.path().join("notifier").display().to_string();
    let plain = sandbox.project("plain", "");
    sandbox.load(&plain, "loaded");
    let log = ProbeLog::default();
    // A console with `screen` pushed.
    let pushed = |screen: Box<dyn crate::screen::Screen>| {
        let mut app = sandbox.app(Coloring::On);
        app.push(screen);
        app
    };
    let allowance = SaveScreen::new("Allow", move || {
        vec![pandra_ops::ConfigChange::McpUse(
            pandra_ops::McpUseRequest {
                name: "cfg".to_owned(),
                agent: notifier.clone(),
                server: "slack".to_owned(),
            },
        )]
    });
    let rows: [(&str, crate::app::App, &str, &str); 4] = [
        (
            "stopping a session",
            pushed(Box::new(ConfirmScreen::new(
                "Stop".to_owned(),
                "Stop it?".to_owned(),
                Box::new(|| crate::testing::ready("stopped")),
            ))),
            "Stop it?",
            "○ Yes    ● No",
        ),
        (
            "an approval",
            pushed(Box::new(ApprovalScreen::new("loaded".to_owned()))),
            "Approve this agent?",
            "○ Approve    ● Don't approve",
        ),
        (
            "an allowance's save",
            pushed(Box::new(allowance)),
            "Allow it?",
            "○ Allow    ● Don't allow",
        ),
        (
            "an operation's question",
            asking(&sandbox, &log, |cx| {
                format!("{:?}", cx.prompter().ask(&allow_it()))
            }),
            "Allow it?",
            "○ Yes    ● No",
        ),
    ];
    for (row, mut app, question, choices) in rows {
        wait_until(&mut app, |shown| shown.contains(question));
        let buffer = drawn(&mut app, 100, 30);
        let rows = lines(&buffer);
        let (y, x) = rows
            .iter()
            .enumerate()
            .find_map(|(y, line)| {
                let at = line.find(question)?;
                Some((y, line[..at].chars().count()))
            })
            .unwrap_or_else(|| panic!("{row}: no question: {rows:#?}"));
        let cell = &buffer[(
            u16::try_from(x).expect("a column"),
            u16::try_from(y).expect("a row"),
        )];
        assert!(
            cell.fg == Color::Cyan && cell.modifier.contains(Modifier::BOLD),
            "{row}: {cell:?}"
        );
        let gutter = &buffer[(
            u16::try_from(x - 2).expect("a column"),
            u16::try_from(y + 1).expect("a row"),
        )];
        assert_eq!(gutter.fg, Color::Cyan, "{row}: the gutter");
        // A row's text from the mark's column, two before the question's, to the pop-up's border.
        let after = |y: usize| -> String {
            let inside: String = rows[y]
                .chars()
                .skip(x - 2)
                .take_while(|&c| c != '┃')
                .collect();
            inside.trim_end().to_owned()
        };
        assert_eq!(
            [after(y), after(y + 1), after(y + 2)],
            [
                format!("◆ {question}"),
                format!("│ {choices}"),
                "└".to_owned()
            ],
            "{row}: {rows:#?}"
        );
    }
}

#[test]
fn a_long_yes_or_no_question_goes_on_in_its_gutter() {
    use crate::screens::confirm::ConfirmScreen;

    let sandbox = crate::testing::Sandbox::new();
    let mut app = sandbox.app(Coloring::On);
    app.push(Box::new(ConfirmScreen::new(
        "Stop".to_owned(),
        "Stop the run of 0123456789ab (registry.example/acme/plain, /home/user/work/project)?"
            .to_owned(),
        Box::new(|| crate::testing::ready("stopped")),
    )));
    wait_until(&mut app, |shown| shown.contains("● No"));
    let rows = lines(&drawn(&mut app, 80, 24));
    let y = rows
        .iter()
        .position(|line| line.contains("◆ Stop"))
        .unwrap_or_else(|| panic!("no question: {rows:#?}"));
    let x = rows[y].find('◆').expect("the mark");
    // The rows from the mark's column to the pop-up's border.
    let after = |y: usize| -> String {
        let inside: String = rows[y][x..].chars().take_while(|&c| c != '┃').collect();
        inside.trim_end().to_owned()
    };
    assert_eq!(
        [after(y), after(y + 1), after(y + 2), after(y + 3)],
        [
            "◆ Stop the run of 0123456789ab (registry.example/acme/plain,",
            "│ /home/user/work/project)?",
            "│ ○ Yes    ● No",
            "└",
        ],
        "{rows:#?}"
    );
}

#[test]
fn a_question_taller_than_the_pop_up_scrolls() {
    let sandbox = crate::testing::Sandbox::new();
    let log = ProbeLog::default();
    let mut app = asking(&sandbox, &log, |cx| {
        let mut message: Vec<String> = (0..30).map(|line| format!("line {line:02}")).collect();
        message.push("Allow it?".to_owned());
        let question = pandra_ops::Question::Confirm {
            message: message.join("\n"),
            default: pandra_ops::ConfirmDefault::No,
        };
        format!("{:?}", cx.prompter().ask(&question))
    });
    wait_until(&mut app, |shown| shown.contains("● No"));
    let frame = lines(&drawn(&mut app, 60, 24));
    // Down to the row above the bottom line, the question and its choices in sight.
    assert!(frame[3].contains("┏Question"), "{frame:?}");
    assert!(frame[22].contains("┗━"), "{frame:?}");
    assert!(frame[4].contains("◆ Allow it?"), "{frame:?}");
    assert!(frame[5].contains("│ line 00"), "{frame:?}");
    assert!(frame[20].contains("│ ○ Yes    ● No"), "{frame:?}");
    assert!(frame[23].contains("pgup/pgdn scroll"), "{frame:?}");
    for _ in 0..5 {
        app.key(crate::testing::key(
            ratatui::crossterm::event::KeyCode::PageDown,
        ));
    }
    let scrolled = lines(&drawn(&mut app, 60, 24));
    assert!(scrolled[19].contains("│ line 29"), "{scrolled:?}");
    assert!(scrolled[20].contains("│ ○ Yes    ● No"), "{scrolled:?}");
}

/// The first row of the pop-up of the console drawn on 160 by 60, the size [`wait_until`] draws
/// on, and how many rows it takes, its border included.
fn pop_up_place(app: &mut crate::app::App) -> (usize, usize) {
    let frame = lines(&drawn(app, 160, 60));
    let top = frame.iter().position(|line| line.contains('┏'));
    let bottom = frame.iter().position(|line| line.contains('┗'));
    match (top, bottom) {
        (Some(top), Some(bottom)) => (top, bottom - top + 1),
        _ => panic!("no pop-up: {frame:#?}"),
    }
}

#[test]
fn a_sequence_keeps_its_pop_up_in_place() {
    use ratatui::crossterm::event::KeyCode;

    use crate::forms::secret::SecretForm;
    use crate::forms::{Form, FormScreen};
    use crate::testing::{key, settle, type_text};

    let sandbox = crate::testing::Sandbox::new();
    sandbox.config("");
    let log = ProbeLog::default();
    // An operation's sequence: a list of eight rows, then a shorter one.
    let mut app = asking(&sandbox, &log, |cx| {
        let prompter = cx.prompter();
        prompter.begin_sequence();
        let rows: Vec<String> = (0..8).map(|row| format!("row {row}")).collect();
        let first = prompter.ask(&list("Which?", &rows));
        let second = prompter.ask(&list("And?", &["one".to_owned(), "two".to_owned()]));
        prompter.end_sequence();
        format!("{first:?} {second:?}")
    });
    wait_until(&mut app, |shown| shown.contains("Which?"));
    let tall = pop_up_place(&mut app);
    app.key(key(KeyCode::Enter));
    wait_until(&mut app, |shown| shown.contains("And?"));
    assert_eq!(pop_up_place(&mut app), tall, "an operation's sequence");

    // A form: its list of the ways to give a secret, then back to the shorter name field.
    let form = |loading: bool| {
        let mut app = sandbox.app(Coloring::On);
        app.push(Box::new(FormScreen::new(
            "New secret",
            Form::new(SecretForm::default()),
        )));
        if loading {
            drawn(&mut app, 160, 60);
        }
        settle(&mut app);
        app
    };
    // Its loading message before the first field holds no place.
    let first = pop_up_place(&mut form(false));
    let mut app = form(true);
    assert_eq!(
        pop_up_place(&mut app),
        first,
        "a form that showed its loading"
    );
    type_text(&mut app, "kc");
    app.key(key(KeyCode::Enter));
    wait_until(&mut app, |shown| shown.contains("How do you want"));
    let tall = pop_up_place(&mut app);
    app.key(key(KeyCode::Esc));
    wait_until(&mut app, |shown| !shown.contains("How do you want"));
    assert_eq!(pop_up_place(&mut app), tall, "a form");
}

#[test]
fn the_pop_up_keeps_its_place_between_questions() {
    use std::sync::{Arc, mpsc};

    use pandra_ops::{Framing, PartFraming};
    use ratatui::crossterm::event::KeyCode;

    use crate::testing::key;

    let sandbox = crate::testing::Sandbox::new();
    sandbox.config("");
    let log = ProbeLog::default();
    let (release, held) = mpsc::channel::<()>();
    let part = Arc::new(PartFraming {
        label: "MCP server".to_owned(),
        name: "slack".to_owned(),
        of: None,
        details: vec!["https://mcp.slack.com/mcp".to_owned()],
        rows: Vec::new(),
        server: Some("slack".to_owned()),
    });
    // A walk of two questions about one part, which holds the question it asks again after
    // Escape until the test has drawn the frame between the two.
    let mut app = asking(&sandbox, &log, move |cx| {
        let prompter = cx.prompter();
        let framing = |question: &str| Framing {
            part: Some(Arc::clone(&part)),
            item: None,
            question: question.to_owned(),
            refused: None,
            allowance: None,
            placeholder: None,
        };
        let rows: Vec<String> = (0..8).map(|row| format!("row {row}")).collect();
        let first = || prompter.ask_framed(&list("Which?", &rows), &framing("Which?"));
        prompter.begin_sequence();
        let mut answers = vec![first()];
        let two = ["one".to_owned(), "two".to_owned()];
        answers.push(prompter.ask_framed(&list("And?", &two), &framing("And?")));
        held.recv().expect("the test releases the walk");
        answers.push(first());
        answers.push(prompter.ask_framed(&list("And?", &two), &framing("And?")));
        prompter.end_sequence();
        format!("{answers:?}")
    });
    wait_until(&mut app, |shown| shown.contains("Which?"));
    let place = pop_up_place(&mut app);
    app.key(key(KeyCode::Enter));
    wait_until(&mut app, |shown| shown.contains("And?"));
    app.key(key(KeyCode::Esc));
    wait_until(&mut app, |shown| !shown.contains("And?"));
    assert_eq!(pop_up_place(&mut app), place, "between the two questions");
    let frame = lines(&drawn(&mut app, 160, 60)).join("\n");
    assert!(
        frame.contains("MCP server  slack  https://mcp.slack.com/mcp"),
        "{frame}"
    );
    assert!(!frame.contains("Asking..."), "{frame}");
    release.send(()).expect("the walk waits");
    for question in ["Which?", "And?"] {
        wait_until(&mut app, |shown| shown.contains(question));
        app.key(key(KeyCode::Enter));
    }
}

#[test]
fn the_pop_up_takes_the_keys_between_questions() {
    use std::sync::mpsc;

    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use crate::app::Outcome;
    use crate::testing::{key, settle};

    let sandbox = crate::testing::Sandbox::new();
    sandbox.config("");
    // Ctrl-C and Ctrl-D each cancel the question asked next.
    for letter in ['c', 'd'] {
        let log = ProbeLog::default();
        let (release, held) = mpsc::channel::<()>();
        // A sequence of two questions, which waits between them until the test releases it.
        let mut app = asking(&sandbox, &log, move |cx| {
            let prompter = cx.prompter();
            prompter.begin_sequence();
            let rows = ["one".to_owned(), "two".to_owned()];
            let first = prompter.ask(&list("Which?", &rows));
            held.recv().expect("the test releases the walk");
            let second = prompter.ask(&list("And?", &rows));
            prompter.end_sequence();
            format!("{first:?} {second:?}")
        });
        wait_until(&mut app, |shown| shown.contains("◆ Which?"));
        app.key(key(KeyCode::Enter));
        wait_until(&mut app, |shown| shown.contains("◇ Which?"));
        // Escape and a typed or pasted text reach neither the pop-up's screen nor the console.
        app.key(key(KeyCode::Esc));
        app.key(key(KeyCode::Char('q')));
        app.paste("pasted");
        let cancel = KeyEvent::new(KeyCode::Char(letter), KeyModifiers::CONTROL);
        assert_eq!(app.key(cancel), Outcome::Continue, "ctrl+{letter}");
        let frame = lines(&drawn(&mut app, 160, 60)).join("\n");
        assert!(frame.contains("◇ Which?"), "ctrl+{letter}: {frame}");
        assert_eq!(
            app.stack.len(),
            1,
            "ctrl+{letter}: the probe's screen is gone: {frame}"
        );
        release.send(()).expect("the walk waits");
        wait_until(&mut app, |_| !log.seen().is_empty());
        settle(&mut app);
        assert_eq!(
            log.seen(),
            ["Ok(Selected([0])) Ok(Cancelled)"],
            "ctrl+{letter}"
        );
        let frame = lines(&drawn(&mut app, 160, 60));
        let field = frame.iter().find_map(|line| {
            let at = line.find("Field:")?;
            Some(line[at..].trim_end_matches([' ', '│', '┃']).to_owned())
        });
        assert_eq!(
            field.as_deref(),
            Some("Field:"),
            "ctrl+{letter}: {frame:#?}"
        );
    }
}

#[test]
fn a_ctrl_c_after_the_last_question_cancels_nothing_later() {
    use std::sync::mpsc;

    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use crate::testing::{key, settle};

    let sandbox = crate::testing::Sandbox::new();
    sandbox.config("");
    let log = ProbeLog::default();
    let (release, held) = mpsc::channel::<()>();
    // A sequence of one question, which waits before it ends, then a question of its own.
    let mut app = asking(&sandbox, &log, move |cx| {
        let prompter = cx.prompter();
        let rows = ["one".to_owned(), "two".to_owned()];
        prompter.begin_sequence();
        let first = prompter.ask(&list("Which?", &rows));
        held.recv().expect("the test releases the walk");
        prompter.end_sequence();
        let later = prompter.ask(&list("Later?", &rows));
        format!("{first:?} {later:?}")
    });
    wait_until(&mut app, |shown| shown.contains("◆ Which?"));
    app.key(key(KeyCode::Enter));
    wait_until(&mut app, |shown| shown.contains("◇ Which?"));
    app.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    release.send(()).expect("the walk waits");
    wait_until(&mut app, |shown| shown.contains("◆ Later?"));
    app.key(key(KeyCode::Enter));
    wait_until(&mut app, |_| !log.seen().is_empty());
    settle(&mut app);
    assert_eq!(log.seen(), ["Ok(Selected([0])) Ok(Selected([0]))"]);
}

/// A list of one choice with `rows`, asked with `message`.
fn list(message: &str, rows: &[String]) -> pandra_ops::Question {
    pandra_ops::Question::Select {
        message: message.to_owned(),
        header: Vec::new(),
        choices: rows
            .iter()
            .map(|row| pandra_ops::Choice {
                cells: vec![row.clone()],
            })
            .collect(),
        selection: pandra_ops::Selection::One,
        cuttable: Vec::new(),
        checked: Vec::new(),
        kept: 0,
    }
}

#[test]
fn the_cursor_shows_only_where_text_is_typed() {
    use ratatui::crossterm::event::KeyCode;

    use crate::testing::{at_cursor, drawn_cursor, key, type_text};

    /// A key, or text typed a character at a time.
    enum Press {
        Key(KeyCode),
        Text(&'static str),
    }
    use Press::{Key, Text};
    // Each row: the keys from the Agents panel, then the cell under the cursor and the end of the
    // text left of it, or no cursor.
    type Want = Option<(&'static str, &'static str)>;
    let rows: [(&str, Vec<Press>, Want); 4] = [
        (
            "the pull field",
            vec![
                Text("p"),
                Text("ghcr.io/acme/x"),
                Key(KeyCode::Left),
                Text("y"),
            ],
            Some(("x", "› ghcr.io/acme/y")),
        ),
        (
            "a panel filter",
            vec![Text("/noti"), Key(KeyCode::Left)],
            Some(("i", "filter: not")),
        ),
        ("a panel", Vec::new(), None),
        (
            "after the pull is cancelled",
            vec![Text("pa"), Key(KeyCode::Esc)],
            None,
        ),
    ];
    for (row, presses, want) in rows {
        let sandbox = crate::testing::Sandbox::new();
        let mut app = sandbox.app(Coloring::Off);
        for press in presses {
            match press {
                Key(code) => {
                    app.key(key(code));
                }
                Text(text) => type_text(&mut app, text),
            }
        }
        let (buffer, cursor) = drawn_cursor(&mut app, 100, 24);
        let shown = cursor.map(|cursor| at_cursor(&buffer, cursor));
        match (shown, want) {
            (Some((under, left)), Some((want_under, want_left))) => {
                assert_eq!(under, want_under, "{row}");
                assert!(left.trim_end().ends_with(want_left), "{row}: {left:?}");
            }
            (shown, want) => assert_eq!(shown.is_none(), want.is_none(), "{row}: {shown:?}"),
        }
    }
}

#[test]
fn an_answer_taken_back_leaves_the_pop_up() {
    use pandra_ops::{Framing, Question, TextCheck};

    let sandbox = crate::testing::Sandbox::new();
    sandbox.config("");
    let log = ProbeLog::default();
    let mut app = asking(&sandbox, &log, |cx| {
        let prompter = cx.prompter();
        let framing = |question: &str, refused: Option<&str>| Framing {
            part: None,
            item: None,
            question: question.to_owned(),
            refused: refused.map(str::to_owned),
            allowance: None,
            placeholder: None,
        };
        let command = |initial: &str| Question::Text {
            message: "Command?".to_owned(),
            default: None,
            initial: initial.to_owned(),
            check: TextCheck::NotBlank,
        };
        prompter.begin_sequence();
        let where_ = ["Command".to_owned()];
        let mut answers =
            vec![prompter.ask_framed(&list("Where?", &where_), &framing("Where?", None))];
        answers.push(prompter.ask_framed(&command(""), &framing("Command?", None)));
        prompter.take_back();
        answers
            .push(prompter.ask_framed(&command("false"), &framing("Command?", Some("it failed"))));
        prompter.end_sequence();
        format!("{answers:?}")
    });
    wait_until(&mut app, |shown| shown.contains("Where?"));
    app.key(crate::testing::key(
        ratatui::crossterm::event::KeyCode::Enter,
    ));
    wait_until(&mut app, |shown| shown.contains("Command?"));
    crate::testing::answer_field(&mut app, "false");
    wait_until(&mut app, |shown| shown.contains("it failed"));

    let frame = lines(&drawn(&mut app, 100, 30)).join("\n");
    assert!(frame.contains("◇ Where?"), "{frame}");
    assert!(!frame.contains("◇ Command?"), "{frame}");
    crate::testing::answer_field(&mut app, "");
}
