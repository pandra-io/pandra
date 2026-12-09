//! The paging keys: Ctrl-F, Ctrl-B, Ctrl-D, and Ctrl-U scroll the main pane from a panel and from
//! the main pane, and leave a text field, a question, and a confirmation their own meanings.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::panes::Focus;
use crate::sections::Section;
use crate::style::Coloring;
use crate::testing::{Probe, ProbeLog, Sandbox, drawn, idle, key, text, type_text, wait_until};

/// A key typed with Ctrl.
fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

/// The first row of the main pane, 20 rows tall, of the console drawn on 160 by 23.
fn first_main_row(app: &mut crate::app::App) -> String {
    let rows = crate::testing::main_lines_at(app, 160, 23);
    assert_eq!(rows.len(), 20, "a pane of 20 rows: {rows:#?}");
    rows[0].trim().to_owned()
}

/// A session's `Log` in the main pane, its header rule, `hi`, and 200 entries of one row each,
/// and the run that writes it.
fn a_log_of_202_rows(sandbox: &Sandbox) -> (std::process::Child, crate::app::App) {
    let (run, harness, mut app) = crate::testing::live(sandbox, 200);
    crate::testing::ticking_until(&mut app, |rows| {
        rows.iter().any(|row| row.ends_with("#1 > hi"))
    });
    std::fs::write(harness.path_dir().join("go"), "").expect("let the run go on");
    crate::testing::ticking_until(&mut app, |rows| {
        rows.iter().any(|row| row.ends_with("#201 > entry 201"))
    });
    (run, app)
}

#[test]
fn paging_keys_scroll_the_main_pane() {
    let sandbox = Sandbox::new();
    let (mut run, mut app) = a_log_of_202_rows(&sandbox);
    // The row, where the focus is, the key that starts the move, the paging key, and the
    // first row after it. From the end the first row is #182, and from the start the rule.
    let rows = [
        (
            "ctrl_b_panel",
            Focus::Panel(Section::Sessions),
            KeyCode::End,
            'b',
            "#162 > entry 162",
        ),
        (
            "ctrl_u_panel",
            Focus::Panel(Section::Sessions),
            KeyCode::End,
            'u',
            "#172 > entry 172",
        ),
        (
            "ctrl_f_panel",
            Focus::Panel(Section::Sessions),
            KeyCode::Home,
            'f',
            "#20 > entry 20",
        ),
        (
            "ctrl_d_panel",
            Focus::Panel(Section::Sessions),
            KeyCode::Home,
            'd',
            "#10 > entry 10",
        ),
        (
            "ctrl_b_main",
            Focus::Main,
            KeyCode::End,
            'b',
            "#162 > entry 162",
        ),
        (
            "ctrl_u_main",
            Focus::Main,
            KeyCode::End,
            'u',
            "#172 > entry 172",
        ),
        (
            "ctrl_f_main",
            Focus::Main,
            KeyCode::Home,
            'f',
            "#20 > entry 20",
        ),
        (
            "ctrl_d_main",
            Focus::Main,
            KeyCode::Home,
            'd',
            "#10 > entry 10",
        ),
    ];
    for (row, focus, from, pressed, expected) in rows {
        // The Sessions panel's number: the stream that follows the run keeps a job running.
        app.key(key(KeyCode::Char('1')));
        if focus == Focus::Main {
            app.key(key(KeyCode::Enter));
        }
        assert_eq!(app.panes.focus(), focus, "{row}");
        app.key(key(from));
        first_main_row(&mut app);
        app.key(ctrl(pressed));
        assert_eq!(first_main_row(&mut app), expected, "{row}");
    }
    let _ = run.kill();
    let _ = run.wait();
}

/// Opens a form over the main pane whose text field holds `abc`.
fn a_field_holding_abc(app: &mut crate::app::App) {
    use crate::forms::secret::SecretForm;
    use crate::forms::{Form, FormScreen};

    app.push(Box::new(FormScreen::new(
        "New secret",
        Form::new(SecretForm::default()),
    )));
    wait_until(app, |shown| shown.contains("◆ Secret name"));
    type_text(app, "abc");
    wait_until(app, |shown| shown.contains("› abc"));
}

/// Opens an operation's question over the main pane.
fn a_question(app: &mut crate::app::App) {
    let log = ProbeLog::default();
    log.queue_change(crate::jobs::Job::new(|cx| async move {
        let question = pandra_ops::Question::Text {
            message: "Name".to_owned(),
            default: None,
            initial: String::new(),
            check: pandra_ops::TextCheck::Any,
        };
        Ok(format!("{:?}", cx.prompter().ask(&question)))
    }));
    app.push(Box::new(Probe::new("probe", &log)));
    app.key(key(KeyCode::F(2)));
    wait_until(app, |shown| shown.contains("◆ Name"));
}

/// What a row opens over the main pane.
type Opens = fn(&mut crate::app::App);

#[test]
fn paging_keys_skip_text_fields_and_questions() {
    let sandbox = Sandbox::new();
    let (mut run, mut app) = a_log_of_202_rows(&sandbox);
    // The row, what opens over the main pane, the key, and what the key takes away: the
    // field's text, which Ctrl-U clears, and the question, which Ctrl-D cancels.
    let rows: [(&str, Opens, char, &str); 2] = [
        ("text_field", a_field_holding_abc, 'u', "› abc"),
        ("question", a_question, 'd', "◆ Name"),
    ];
    for (row, open, pressed, gone) in rows {
        app.key(key(KeyCode::End));
        let before = first_main_row(&mut app);
        open(&mut app);
        app.key(ctrl(pressed));
        assert!(!text(&drawn(&mut app, 160, 60)).contains(gone), "{row}");
        for _ in 0..3 {
            if app.stack.is_empty() {
                break;
            }
            app.key(key(KeyCode::Esc));
        }
        assert!(app.stack.is_empty(), "{row}");
        assert_eq!(first_main_row(&mut app), before, "{row}: the log moved");
    }
    let _ = run.kill();
    let _ = run.wait();
}

#[test]
fn a_confirmation_scrolls_with_page_keys_alone() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::screens::confirm::ConfirmScreen;

    let sandbox = Sandbox::new();
    let question = format!(
        "Stop the run in {} END?",
        "/a/rather/long/workspace/path ".repeat(20)
    );
    let first_line = |app: &mut crate::app::App| {
        crate::testing::popup_lines(app, 60, 15)
            .first()
            .cloned()
            .expect("a pop-up")
    };
    // The row, the key, and whether the confirmation is still open after it.
    let rows = [
        ("ctrl_f", 'f', true),
        ("ctrl_b", 'b', true),
        ("ctrl_u", 'u', true),
        ("ctrl_d", 'd', false),
    ];
    for (row, pressed, open) in rows {
        let stopped = Arc::new(AtomicBool::new(false));
        let ran = Arc::clone(&stopped);
        let mut app = sandbox.app(Coloring::On);
        app.push(Box::new(ConfirmScreen::new(
            "Stop".to_owned(),
            question.clone(),
            Box::new(move || {
                ran.store(true, Ordering::SeqCst);
                crate::testing::ready("stopped")
            }),
        )));
        idle(&mut app);
        let top = first_line(&mut app);
        app.key(key(KeyCode::PageDown));
        let scrolled = first_line(&mut app);
        assert_ne!(scrolled, top, "{row}: PgDn scrolls");
        app.key(ctrl(pressed));
        assert_eq!(!app.stack.is_empty(), open, "{row}");
        if open {
            assert_eq!(first_line(&mut app), scrolled, "{row}");
        }
        idle(&mut app);
        assert!(!stopped.load(Ordering::SeqCst), "{row}: nothing is stopped");
    }
}

#[test]
fn ctrl_d_on_an_agent_runs_no_dry_run() {
    let sandbox = Sandbox::new();
    sandbox.project("plain", "");
    // Each row: where the focus is.
    for (row, main) in [("panel", false), ("main", true)] {
        let mut app = sandbox.app(Coloring::On);
        crate::testing::focus_panel(&mut app, Section::Agents);
        if main {
            crate::testing::open_main(&mut app);
        }
        assert_eq!(
            app.key(ctrl('d')),
            crate::app::Outcome::Continue,
            "{row}: Ctrl-D is not `d`"
        );
    }
}

/// A pop-up of 50 lines, `line 1` to `line 50`, that scrolls and takes no text.
type ScrollsOpen = fn() -> Box<dyn crate::screen::Screen>;

fn a_whole_text() -> Box<dyn crate::screen::Screen> {
    let text: Vec<String> = (1..=50).map(|n| format!("line {n}")).collect();
    let whole = crate::screens::package::Whole {
        title: "Prompt",
        text: std::sync::Arc::from(text.join("\n")),
    };
    Box::new(crate::screens::whole::TextScreen::new(&whole, "plain"))
}

fn a_notice() -> Box<dyn crate::screen::Screen> {
    let text: Vec<String> = (1..=50).map(|n| format!("line {n}")).collect();
    Box::new(crate::screens::message::NoticeScreen::of(
        "Notice",
        vec![crate::text::ErrorView::notice(&text.join("\n"))],
    ))
}

#[test]
fn paging_keys_scroll_a_pop_up_that_takes_no_text() {
    let sandbox = Sandbox::new();
    let first_line = |app: &mut crate::app::App| {
        crate::testing::popup_lines(app, 60, 24)
            .first()
            .cloned()
            .expect("a pop-up")
    };
    // The row, the pop-up, the keys typed with Ctrl, and its first line after them, in a pop-up
    // of 16 lines: a page is 16 lines, and half a page 8.
    let rows: [(&str, ScrollsOpen, &[char], &str); 4] = [
        ("whole_text_down", a_whole_text, &['f', 'd'], "line 25"),
        (
            "whole_text_up",
            a_whole_text,
            &['f', 'f', 'b', 'u'],
            "line 9",
        ),
        ("notice_down", a_notice, &['f', 'd'], "line 25"),
        ("notice_up", a_notice, &['f', 'f', 'b', 'u'], "line 9"),
    ];
    for (row, open, keys, expected) in rows {
        let mut app = sandbox.app(Coloring::On);
        app.push(open());
        // The console draws a pop-up before it takes a key for it.
        first_line(&mut app);
        for &letter in keys {
            app.key(ctrl(letter));
            first_line(&mut app);
        }
        assert_eq!(first_line(&mut app), expected, "{row}");
    }
}
