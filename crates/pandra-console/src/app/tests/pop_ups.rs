//! Where pop-ups open and how tall they are.

use ratatui::crossterm::event::KeyCode;

use super::{NAME_ASKED, a_name};
use crate::prompter::Prompt;
use crate::sections::Section;
use crate::style::Coloring;
use crate::testing::{
    PATIENCE, Sandbox, drawn, focus_panel, idle, key, lines, settle, text, type_text, wait_until,
};

#[test]
fn pushed_screens_open_in_the_middle() {
    let sandbox = Sandbox::new();
    sandbox.config("");
    let mut app = sandbox.app(Coloring::On);
    focus_panel(&mut app, Section::Secrets);
    app.key(key(KeyCode::Char('n')));
    settle(&mut app);
    let frame = lines(&drawn(&mut app, 80, 24));
    assert!(frame[0].starts_with("┌[0] Settings"), "{frame:?}");
    let top = frame
        .iter()
        .find(|line| line.contains("New secret"))
        .unwrap_or_else(|| panic!("no pop-up: {frame:?}"));
    let border: Vec<char> = top.chars().collect();
    assert_eq!((border[1], border[78]), ('┏', '┓'), "{top}");
    // An operation's question over it is the one pop-up shown.
    let form = app.stack.last().expect("the form").id;
    app.act(
        form,
        crate::screen::Action::Run(crate::jobs::Job::new(|cx| async move {
            Ok(format!("{:?}", cx.prompter().ask(&a_name())))
        })),
    );
    wait_until(&mut app, |shown| shown.contains(NAME_ASKED));
    let frame = lines(&drawn(&mut app, 80, 24));
    assert!(
        frame.iter().any(|line| line.contains("Question")),
        "{frame:?}"
    );
    assert!(
        !frame.iter().any(|line| line.contains("New secret")),
        "{frame:?}"
    );
    type_text(&mut app, "z");
    app.key(key(KeyCode::Enter));
    settle(&mut app);
    let frame = lines(&drawn(&mut app, 80, 24));
    assert!(
        frame.iter().any(|line| line.contains("New secret")),
        "{frame:?}"
    );
}

fn pop_up_rows(app: &mut crate::app::App) -> usize {
    let frame = lines(&drawn(app, 80, 24));
    let top = frame.iter().position(|line| line.contains('┏'));
    let bottom = frame.iter().position(|line| line.contains('┗'));
    match (top, bottom) {
        (Some(top), Some(bottom)) => bottom - top + 1,
        _ => panic!("no pop-up: {frame:#?}"),
    }
}

#[test]
fn a_pop_up_is_as_tall_as_its_lines() {
    use crate::forms::shared::Sharing;
    use crate::forms::target::{TargetEdit, TargetField};
    use crate::forms::{Form, FormScreen};
    use crate::screens::confirm::ConfirmScreen;
    use crate::screens::message::{ErrorScreen, NoticeScreen};
    use pandra_protocol::HarnessKind;

    let sandbox = Sandbox::new();
    sandbox.config("");
    let thirty: Vec<String> = (1..=30).map(|line| format!("line {line:02}")).collect();
    let rows: [(&str, Box<dyn crate::screen::Screen>, usize); 4] = [
        (
            "a notice of three lines",
            Box::new(NoticeScreen::of(
                "Notice",
                vec![crate::text::ErrorView::notice("one\ntwo\nthree")],
            )),
            5,
        ),
        (
            "a confirmation of one question",
            Box::new(ConfirmScreen::new(
                "Stop".to_owned(),
                "Stop it?".to_owned(),
                Box::new(|| crate::testing::ready("stopped")),
            )),
            5,
        ),
        (
            "a target's effort",
            // Its heading, the title, is left out.
            Box::new(FormScreen::new(
                "target work",
                Form::new(TargetEdit {
                    name: "work".to_owned(),
                    harness: HarnessKind::ClaudeCode,
                    field: TargetField::Effort,
                    current: None,
                    sharing: Sharing::default(),
                }),
            )),
            9,
        ),
        (
            "an error of 30 lines",
            Box::new(ErrorScreen::new(crate::text::ErrorView::notice(
                &thirty.join("\n"),
            ))),
            18,
        ),
    ];
    for (row, screen, height) in rows {
        let mut app = sandbox.app(Coloring::On);
        app.push(screen);
        idle(&mut app);
        assert_eq!(pop_up_rows(&mut app), height, "{row}");
        if row == "an error of 30 lines" {
            for _ in 0..30 {
                app.key(key(KeyCode::PageDown));
            }
            let shown = text(&drawn(&mut app, 80, 24));
            assert!(shown.contains("line 30"), "{row}: {shown}");
        }
    }
}

#[test]
fn a_confirmation_taller_than_its_pop_up_scrolls_to_its_end() {
    use crate::screens::confirm::ConfirmScreen;

    let sandbox = Sandbox::new();
    let mut app = sandbox.app(Coloring::On);
    let question = format!(
        "Stop the run in {} END?",
        "/a/rather/long/workspace/path ".repeat(20)
    );
    app.push(Box::new(ConfirmScreen::new(
        "Stop".to_owned(),
        question,
        Box::new(|| crate::testing::ready("stopped")),
    )));
    idle(&mut app);
    assert!(
        !text(&drawn(&mut app, 60, 15)).contains("END?"),
        "cut by the pop-up"
    );
    for _ in 0..20 {
        app.key(key(KeyCode::PageDown));
    }
    assert!(
        text(&drawn(&mut app, 60, 15)).contains("END?"),
        "its end, after PgDn"
    );
}

#[test]
fn a_question_sent_before_its_pop_up_closed_is_not_shown() {
    let sandbox = Sandbox::new();
    sandbox.config("");
    let _claude = sandbox.harness();
    let mut app = sandbox.app_on(Section::Targets);
    // The console takes questions through `held`, so the walk's first one waits unseen.
    let (sender, held) = std::sync::mpsc::channel();
    let asked = app
        .prompts
        .replace(held)
        .expect("the console takes questions");
    app.key(key(KeyCode::Char('n')));
    let mut sent = Vec::new();
    while !matches!(sent.last(), Some(Prompt::Ask { .. })) {
        sent.push(asked.recv_timeout(PATIENCE).expect("the walk asks"));
    }

    app.key(key(KeyCode::Esc));
    // The question reaches the console only now, after the pop-up closed.
    for prompt in sent {
        sender.send(prompt).expect("the console takes it");
    }
    let forward = std::thread::spawn(move || {
        while let Ok(prompt) = asked.recv_timeout(PATIENCE) {
            if sender.send(prompt).is_err() {
                break;
            }
        }
    });
    idle(&mut app);
    assert!(app.stack.is_empty());
    assert!(
        !text(&drawn(&mut app, 160, 60)).contains("Which harness does it use?"),
        "a question of the closed walk"
    );
    // The walk ended, so another starts.
    app.key(key(KeyCode::Char('n')));
    wait_until(&mut app, |shown| {
        shown.contains("◆ Which harness does it use?")
    });
    drop(app);
    forward.join().expect("the forwarding thread");
}
