use std::fmt::Write as _;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Color, Modifier};

use ratatui::layout::Rect;

use crate::app::Outcome;
use crate::sections::Section;
use crate::style::Coloring;
use crate::testing::{
    Probe, ProbeLog, Sandbox, drawn, focus_panel, idle, key, lines, main_lines, panel_lines,
    settle, text, type_text, wait_until,
};
use crate::text::Naming;

mod colors;
mod copy;
mod links;
mod modes;
mod questions;

#[test]
fn the_filter_keeps_rows_with_every_word() {
    let sandbox = Sandbox::new();
    sandbox.config(
        "[secrets.alpha-one]\nenv = \"ONE\"\n\n[secrets.beta-one]\nenv = \"BETA\"\n\n[secrets.alpha-two]\nenv = \"TWO\"\n",
    );
    let mut app = sandbox.app(Coloring::On);
    focus_panel(&mut app, Section::Secrets);
    app.key(key(KeyCode::Char('/')));
    // `q` and `4` are typed into the filter, not taken as keys of the console.
    type_text(&mut app, "ALPHA one q4");
    app.key(key(KeyCode::Backspace));
    app.key(key(KeyCode::Backspace));
    app.key(key(KeyCode::Backspace));
    app.key(key(KeyCode::Enter));
    let shown = panel_lines(&mut app, Section::Secrets).join("\n");
    assert!(shown.contains("alpha-one"), "{shown}");
    assert!(!shown.contains("beta-one"), "{shown}");
    assert!(!shown.contains("alpha-two"), "{shown}");
    // Kept once typed: the console's keys work again.
    assert_eq!(app.key(key(KeyCode::Char('q'))), Outcome::Quit);
}

#[test]
fn a_small_terminal_keeps_the_form() {
    let sandbox = Sandbox::new();
    let mut app = sandbox.app(Coloring::On);
    app.push(Box::new(Probe::new("form", &ProbeLog::default())));
    type_text(&mut app, "abc");
    let small = lines(&drawn(&mut app, 50, 10));
    assert_eq!(small[0], "The console needs at least 60 by 15 characters");
    assert!(!small.concat().contains("abc"), "{small:?}");
    // What the small terminal hides takes nothing typed meanwhile.
    type_text(&mut app, "x");
    assert!(text(&drawn(&mut app, 80, 24)).contains("Field: abc "));
}

#[test]
fn an_invalid_file_shows_its_problems() {
    let sandbox = Sandbox::new();
    sandbox.config("[targets.work]\nharnes = \"claude-code\"\n");
    let mut app = sandbox.app(Coloring::On);
    for section in Section::ALL {
        focus_panel(&mut app, section);
        assert_eq!(
            panel_lines(&mut app, section)[0],
            "error",
            "{section:?}: one row in the panel"
        );
        // The message names the file by its path, longer than the pane, so it wraps.
        let shown = main_lines(&mut app).join(" ");
        let shown = shown.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            shown.contains("the configuration cannot be used (2 problems)"),
            "{section:?}: {shown}"
        );
        assert!(
            shown.contains("config.toml:2: unknown key \"harnes\" in [targets.work]"),
            "{section:?}: {shown}"
        );
    }
}

#[test]
fn no_color_keeps_the_hierarchy() {
    let sandbox = Sandbox::new();
    sandbox.config("[secrets.one]\nenv = \"ONE\"\n\n[secrets.two]\nenv = \"TWO\"\n");
    let mut app = sandbox.app(Coloring::Off);
    focus_panel(&mut app, Section::Secrets);
    app.key(key(KeyCode::Down));
    idle(&mut app);
    let buffer = drawn(&mut app, 120, 40);
    let arrangement = crate::layout::arrange(Rect::new(0, 0, 120, 40), &app.panes.view(app.mode));
    let panel = arrangement.panels[5];
    assert_eq!(
        buffer[(panel.x, panel.y)].symbol(),
        "┏",
        "the focused panel"
    );
    let row = (panel.y..panel.bottom())
        .find(|&y| buffer[(panel.x + 1, y)].symbol() == "t")
        .expect("the row of secret two");
    assert!(
        buffer[(panel.x + 1, row)]
            .modifier
            .contains(Modifier::REVERSED),
        "the selected row"
    );
    let main = arrangement.main;
    assert!(
        buffer[(main.x + 1, main.y)]
            .modifier
            .contains(Modifier::REVERSED),
        "the current tab"
    );
    let colored: Vec<_> = buffer
        .content
        .iter()
        .filter(|cell| cell.fg != Color::Reset || cell.bg != Color::Reset)
        .map(|cell| cell.symbol().to_owned())
        .collect();
    assert!(colored.is_empty(), "{colored:?}");
}

#[test]
fn untrusted_text_is_escaped() {
    let sandbox = Sandbox::new();
    sandbox.config("[secrets.tok]\ncommand = \"printf x\\u001b[2J\\u202e\"\n");
    let mut app = sandbox.app(Coloring::On);
    focus_panel(&mut app, Section::Secrets);
    let shown = text(&drawn(&mut app, 120, 40));
    assert!(shown.contains(r"printf x\u{1b}[2J\u{202e}"), "{shown}");
    assert!(!shown.contains('\u{1b}'), "{shown:?}");
    assert!(!shown.contains('\u{202e}'), "{shown:?}");
}

#[test]
fn ctrl_c_at_a_question_cancels_it_and_keeps_the_console() {
    use pandra_ops::{ConfirmDefault, Question};
    use ratatui::crossterm::event::{KeyEvent, KeyModifiers};

    use crate::jobs::Job;

    let sandbox = Sandbox::new();
    let mut app = sandbox.app(Coloring::On);
    let log = ProbeLog::default();
    log.queue_change(Job::new(|cx| async move {
        let answer = cx.prompter().ask(&Question::Confirm {
            message: "Allow it?".to_owned(),
            default: ConfirmDefault::No,
        });
        Ok(format!("{answer:?}"))
    }));
    app.push(Box::new(Probe::new("probe", &log)));
    app.key(key(KeyCode::F(2)));
    wait_until(&mut app, |shown| shown.contains("● No"));
    let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert_eq!(app.key(ctrl_c), Outcome::Continue);
    settle(&mut app);
    assert_eq!(log.seen(), ["Ok(Cancelled)"]);
    assert!(!text(&drawn(&mut app, 100, 30)).contains("Allow it?"));
}

#[test]
fn q_and_ctrl_c_close_the_console() {
    use ratatui::crossterm::event::{KeyEvent, KeyModifiers};

    let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    let rows = [
        ("q", key(KeyCode::Char('q')), false),
        ("ctrl+c", ctrl_c, false),
        ("ctrl+c while a filter is typed", ctrl_c, true),
        ("ctrl+c at the help screen", ctrl_c, false),
    ];
    let sandbox = Sandbox::new();
    for (row, pressed, filtering) in rows {
        let mut app = sandbox.app(Coloring::On);
        if filtering {
            app.key(key(KeyCode::Char('/')));
        }
        if row.ends_with("help screen") {
            app.key(key(KeyCode::Char('?')));
        }
        assert_eq!(app.key(pressed), Outcome::Quit, "{row}");
    }
}

#[test]
fn an_operations_warning_shows_in_the_bottom_line() {
    use pandra_protocol::{Event, Issue, IssueCode};

    use crate::jobs::Job;

    let sandbox = Sandbox::new();
    let mut app = sandbox.app(Coloring::On);
    let log = ProbeLog::default();
    log.queue_load(Job::new(|cx| async move {
        cx.emit(Event::Warning(Issue {
            code: IssueCode::KeyUnknown,
            message: "config.toml:3: unknown key \"x\"".to_owned(),
            details: None,
        }));
        Ok(String::new())
    }));
    app.push(Box::new(Probe::new("probe", &log)));
    settle(&mut app);
    let shown = lines(&drawn(&mut app, 100, 30));
    assert!(
        shown[29].starts_with("config.toml:3: unknown key \"x\""),
        "{}",
        shown[29]
    );
}

/// A console whose probe screen runs `asks`, an operation's questions, on F2.
fn asking<F>(sandbox: &Sandbox, log: &ProbeLog, asks: F) -> crate::app::App
where
    F: FnOnce(&pandra_ops::Context) -> String + Send + 'static,
{
    let mut app = sandbox.app(Coloring::On);
    log.queue_change(crate::jobs::Job::new(
        move |cx| async move { Ok(asks(&cx)) },
    ));
    app.push(Box::new(Probe::new("probe", log)));
    app.key(key(KeyCode::F(2)));
    app
}

fn allow_it() -> pandra_ops::Question {
    pandra_ops::Question::Confirm {
        message: "Allow it?".to_owned(),
        default: pandra_ops::ConfirmDefault::No,
    }
}

/// The start of a text field's row.
const FIELD: &str = "│ › ";

/// What a pop-up shows once [`a_name`] is asked: its question at the pop-up's left edge.
const NAME_ASKED: &str = "┃ ◆ Name ";

fn a_name() -> pandra_ops::Question {
    pandra_ops::Question::Text {
        message: "Name".to_owned(),
        default: None,
        initial: String::new(),
        check: pandra_ops::TextCheck::Any,
    }
}

#[test]
fn a_small_terminal_takes_no_answer() {
    use ratatui::crossterm::event::{KeyEvent, KeyModifiers};

    let sandbox = Sandbox::new();
    let log = ProbeLog::default();
    let mut app = asking(&sandbox, &log, |cx| {
        format!("{:?}", cx.prompter().ask(&allow_it()))
    });
    wait_until(&mut app, |shown| shown.contains("● No"));
    drawn(&mut app, 50, 10);
    app.key(key(KeyCode::Char('y')));
    app.key(key(KeyCode::Enter));
    // Still asked; a cancel is still taken.
    assert!(text(&drawn(&mut app, 100, 30)).contains("● No"));
    drawn(&mut app, 50, 10);
    app.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    settle(&mut app);
    assert_eq!(log.seen(), ["Ok(Cancelled)"]);
}

#[test]
fn only_enter_answers_a_yes_or_no_question() {
    use ratatui::crossterm::event::{KeyEvent, KeyModifiers};

    let enter = key(KeyCode::Enter);
    let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    // Each row's keys before its last leave the question asked; Enter answers with the choice
    // selected, and nothing typed before it reaches the next question.
    let rows = [
        ("enter on the first choice", vec![], enter, "Ok(No)"),
        ("y", vec![key(KeyCode::Char('y'))], enter, "Ok(Yes)"),
        (
            "a typed yes",
            vec![
                key(KeyCode::Char('y')),
                key(KeyCode::Char('e')),
                key(KeyCode::Char('s')),
            ],
            enter,
            "Ok(Yes)",
        ),
        ("left", vec![key(KeyCode::Left)], enter, "Ok(Yes)"),
        (
            "y then n",
            vec![key(KeyCode::Char('y')), key(KeyCode::Char('n'))],
            enter,
            "Ok(No)",
        ),
        (
            "left then right",
            vec![key(KeyCode::Left), key(KeyCode::Right)],
            enter,
            "Ok(No)",
        ),
        (
            "a ctrl+c after y",
            vec![key(KeyCode::Char('y'))],
            ctrl_c,
            "Ok(Cancelled)",
        ),
    ];
    let sandbox = Sandbox::new();
    for (row, before, last, expected) in rows {
        let log = ProbeLog::default();
        let mut app = asking(&sandbox, &log, |cx| {
            let allowed = cx.prompter().ask(&allow_it());
            let name = cx.prompter().ask(&a_name());
            format!("{allowed:?} {name:?}")
        });
        wait_until(&mut app, |shown| shown.contains("● No"));
        for pressed in before {
            assert_eq!(app.key(pressed), Outcome::Continue, "{row}");
            let shown = text(&drawn(&mut app, 100, 30));
            assert!(
                shown.contains("◆ Allow it?"),
                "{row}: answered early: {shown}"
            );
        }
        app.key(last);
        wait_until(&mut app, |shown| shown.contains(NAME_ASKED));
        let shown = lines(&drawn(&mut app, 100, 30));
        let field = shown
            .iter()
            .find_map(|line| line.split_once(FIELD))
            .map(|(_, rest)| rest.split('┃').next().unwrap_or_default().trim().to_owned());
        assert_eq!(field.as_deref(), Some(""), "{row}: nothing typed yet");
        type_text(&mut app, "z");
        app.key(key(KeyCode::Enter));
        settle(&mut app);
        assert_eq!(log.seen(), [format!("{expected} Ok(Text(\"z\"))")], "{row}");
    }
}

#[test]
fn the_smallest_terminal_shows_every_section_and_the_help() {
    let sandbox = Sandbox::new();
    let mut app = sandbox.app(Coloring::On);
    let shown = text(&drawn(&mut app, 60, 15));
    // A third of 60 columns holds 18 of a title.
    for title in [
        "[0] Settings",
        "[1] Sessions",
        "[2] Agents",
        "[3] Targets - Harn",
        "[4] MCP configurat",
        "[5] Secrets",
    ] {
        assert!(shown.contains(title), "{title}: {shown}");
    }
    // The keys pop-up keeps its selected row and the box that explains it.
    app.key(key(KeyCode::Char('?')));
    let shown = text(&drawn(&mut app, 60, 15));
    for part in ["Open the agent's parts", "Focuses the main pane"] {
        assert!(shown.contains(part), "{part}: {shown}");
    }
}

#[test]
fn a_list_scrolls_to_its_selection() {
    let sandbox = Sandbox::new();
    let mut config = String::new();
    for index in 0..30 {
        writeln!(config, "[secrets.s{index:02}]\nenv = \"S{index:02}\"\n")
            .expect("write to a string");
    }
    sandbox.config(&config);
    let mut app = sandbox.app(Coloring::Off);
    focus_panel(&mut app, Section::Secrets);
    assert!(!text(&drawn(&mut app, 100, 15)).contains("s12"));
    for _ in 0..12 {
        app.key(key(KeyCode::Char('j')));
    }
    let buffer = drawn(&mut app, 100, 15);
    let row = lines(&buffer)
        .iter()
        .position(|line| line.starts_with("┃s12"))
        .expect("the selected row in sight");
    let row = u16::try_from(row).expect("a row of the frame");
    assert!(buffer[(1, row)].modifier.contains(Modifier::REVERSED));
}

#[test]
fn a_notice_keeps_every_warning_under_a_short_title() {
    let sandbox = Sandbox::new();
    let mut app = sandbox.app(Coloring::On);
    let first = format!(
        "MCP server \"{}\" of acme claims io.github.acme/notes 1.0.0, but the registry does not serve it",
        "n".repeat(40)
    );
    let notice = format!("{first}\nsecond warning\nthird warning");
    app.push(Box::new(crate::screens::message::NoticeScreen::of(
        "Notice",
        vec![crate::text::ErrorView::notice(&notice)],
    )));
    assert!(text(&drawn(&mut app, 60, 15)).contains("┏Notice━"));
    let mut seen = String::new();
    for _ in 0..10 {
        let shown: String = lines(&drawn(&mut app, 60, 15))
            .iter()
            .filter_map(|line| line.split('┃').nth(1))
            .map(str::to_owned)
            .collect();
        seen.push_str(&shown);
        app.key(key(KeyCode::Down));
    }
    let seen: String = seen.split_whitespace().collect();
    for warning in [first.as_str(), "second warning", "third warning"] {
        let warning: String = warning.split_whitespace().collect();
        assert!(seen.contains(&warning), "{warning}: {seen}");
    }
}

#[test]
fn a_control_key_is_not_a_screens_letter() {
    let sandbox = Sandbox::new();
    sandbox.project("plain", "");
    let mut app = sandbox.app(Coloring::On);
    // Ctrl-D, which a closed standard input also sends, and Ctrl-P are not `d` and `p`.
    for letter in ['d', 'p'] {
        let outcome = app.key(KeyEvent::new(KeyCode::Char(letter), KeyModifiers::CONTROL));
        assert_eq!(outcome, Outcome::Continue, "{letter}");
        assert!(app.stack.is_empty(), "{letter}");
    }
    // The letter itself is the key.
    assert_eq!(
        app.key(key(KeyCode::Char('d'))),
        Outcome::Handoff(crate::HandoffCommand::DryRun {
            reference: "plain".to_owned()
        })
    );
}

/// A job that emits `phase`'s progress of `subject` and then gives `value`, held until the test
/// releases it when `held` is given.
fn progressing(
    subject: &'static str,
    value: &'static str,
    held: Option<std::sync::mpsc::Receiver<()>>,
) -> crate::jobs::Job {
    use pandra_protocol::{Event, Phase};

    crate::jobs::Job::new(move |cx| async move {
        cx.emit(Event::Progress {
            phase: Phase::Building,
            subject: Some(subject.to_owned()),
        });
        if let Some(held) = held {
            let _ = held.recv();
        }
        Ok(value.to_owned())
    })
}

/// The bottom line of the console drawn on 100 by 30, before the keys.
fn bottom_line(app: &mut crate::app::App) -> String {
    let line = lines(&drawn(app, 100, 30))[29].clone();
    match line.split_once("  ") {
        Some((notice, _)) => notice.to_owned(),
        // Only the keys.
        None => String::new(),
    }
}

#[test]
fn a_changes_progress_stays_while_it_runs_and_leaves_when_it_ends() {
    let sandbox = Sandbox::new();
    let mut app = sandbox.app(Coloring::On);
    let log = ProbeLog::default();
    let (release, held) = std::sync::mpsc::channel();
    log.queue_change(progressing("acme 1.0.0", "done", Some(held)));
    app.push(Box::new(Probe::new("probe", &log)));
    app.key(key(KeyCode::F(2)));
    wait_until(&mut app, |shown| shown.contains("Building acme 1.0.0..."));
    // A key does not clear what a running change is doing.
    app.key(key(KeyCode::Down));
    assert_eq!(bottom_line(&mut app), "Building acme 1.0.0...");
    release.send(()).expect("the change waits");
    settle(&mut app);
    assert_eq!(bottom_line(&mut app), "");
}

#[test]
fn a_reload_shows_no_progress_and_keeps_a_changes_notice() {
    use pandra_protocol::Event;

    let sandbox = Sandbox::new();
    let mut app = sandbox.app(Coloring::On);
    let log = ProbeLog::default();
    log.queue_load(progressing("first 0.1.0", "first", None));
    app.push(Box::new(Probe::new("probe", &log)));
    settle(&mut app);
    assert_eq!(bottom_line(&mut app), "", "a load shows no progress");
    log.queue_change(crate::jobs::Job::new(|cx| async move {
        cx.emit(Event::Notice(vec!["Saved".to_owned()]));
        Ok("saved".to_owned())
    }));
    // The reload that follows the change builds again.
    log.queue_load(progressing("notifier 0.1.0", "reloaded", None));
    app.key(key(KeyCode::F(2)));
    idle(&mut app);
    assert_eq!(log.seen(), vec!["first", "saved", "reloaded"]);
    assert_eq!(bottom_line(&mut app), "Saved");
}

#[test]
fn a_question_shows_only_its_own_keys() {
    let sandbox = Sandbox::new();
    let log = ProbeLog::default();
    let mut app = asking(&sandbox, &log, |cx| {
        format!("{:?}", cx.prompter().ask(&a_name()))
    });
    wait_until(&mut app, |shown| shown.contains(NAME_ASKED));
    // `q` and `?` are typed into the field, so the console's keys are not listed.
    assert_eq!(
        lines(&drawn(&mut app, 100, 30))[29],
        "enter answer · ctrl+u clear · esc cancel"
    );
}

#[test]
fn a_question_takes_the_place_of_the_progress_before_it() {
    use pandra_protocol::{Event, Phase};

    let sandbox = Sandbox::new();
    let log = ProbeLog::default();
    let mut app = asking(&sandbox, &log, |cx| {
        cx.emit(Event::Progress {
            phase: Phase::Building,
            subject: Some("notifier 0.1.0".to_owned()),
        });
        format!("{:?}", cx.prompter().ask(&a_name()))
    });
    wait_until(&mut app, |shown| shown.contains(NAME_ASKED));
    // The change waits for the answer: it builds nothing meanwhile.
    assert_eq!(bottom_line(&mut app), "");
}

#[test]
fn progress_that_arrives_while_a_question_waits_is_not_shown() {
    use pandra_protocol::{Event, Phase};

    let sandbox = Sandbox::new();
    let mut app = sandbox.app(Coloring::On);
    let log = ProbeLog::default();
    log.queue_load(crate::jobs::Job::new(|cx| async move {
        Ok(format!("{:?}", cx.prompter().ask(&a_name())))
    }));
    app.push(Box::new(Probe::new("probe", &log)));
    wait_until(&mut app, |shown| shown.contains(NAME_ASKED));
    // A change's progress that the console reads after the question is open, as it can when the
    // operation emitted it just before it asked.
    let (started_tx, started) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let probe = app.stack.last().expect("the probe").id;
    app.act(
        probe,
        crate::screen::Action::Run(crate::jobs::Job::new(move |cx| async move {
            cx.emit(Event::Progress {
                phase: Phase::Building,
                subject: Some("notifier 0.1.0".to_owned()),
            });
            let _ = started_tx.send(());
            let _ = released.recv();
            Ok(String::new())
        })),
    );
    started.recv().expect("the change starts");
    app.receive(std::time::Duration::ZERO);
    assert_eq!(bottom_line(&mut app), "");
    release.send(()).expect("the change waits");
}

#[test]
fn pushed_screens_open_in_the_middle() {
    let sandbox = Sandbox::new();
    sandbox.config("[targets.work]\nharness = \"claude-code\"\n");
    let mut app = sandbox.app(Coloring::On);
    focus_panel(&mut app, Section::Targets);
    app.key(key(KeyCode::Char('n')));
    settle(&mut app);
    let frame = lines(&drawn(&mut app, 80, 24));
    assert!(frame[0].starts_with("┌[0] Settings"), "{frame:?}");
    let top = frame
        .iter()
        .find(|line| line.contains("New target"))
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
        !frame.iter().any(|line| line.contains("New target")),
        "{frame:?}"
    );
    type_text(&mut app, "z");
    app.key(key(KeyCode::Enter));
    settle(&mut app);
    let frame = lines(&drawn(&mut app, 80, 24));
    assert!(
        frame.iter().any(|line| line.contains("New target")),
        "{frame:?}"
    );
}

#[test]
fn an_open_blockers_pop_up_shows_a_blocker_fixed_elsewhere() {
    let sandbox = Sandbox::new();
    sandbox.config("");
    let harness = sandbox.harness();
    sandbox.project("needs", "\n[env.NEEDED_VAR]\nrequired = true\n");
    let mut app = sandbox.app(Coloring::On);
    app.key(key(KeyCode::Char('r')));
    wait_until(&mut app, |shown| {
        shown.contains("These keep it from running")
    });
    sandbox.config("[agents.needs]\nenv.NEEDED_VAR = \"set\"\n");
    app.tick();
    wait_until(&mut app, |shown| shown.contains("Nothing blocks it now"));
    assert_eq!(app.take_handoff(), None);
    // No row is numbered any more, so a digit does nothing, and Enter runs it.
    assert!(
        !matches!(app.key(key(KeyCode::Char('1'))), Outcome::Handoff(_)),
        "a digit"
    );
    assert!(
        matches!(app.key(key(KeyCode::Enter)), Outcome::Handoff(_)),
        "Enter"
    );
    let runs: Vec<_> = harness
        .invocations()
        .into_iter()
        .filter(|invocation| !invocation.argv.iter().any(|arg| arg == "--version"))
        .collect();
    assert_eq!(runs, Vec::new());
}

#[test]
fn a_selection_at_the_load_cap_is_loaded_once_a_load_ends() {
    use crate::jobs::{MAX_LOADS, ScreenId};
    use crate::testing::held;

    let sandbox = Sandbox::new();
    sandbox.project("alpha", "");
    sandbox.project("beta", "");
    sandbox.config(
        "[targets.work]\nharness = \"claude-code\"\n\n[targets.home]\nharness = \"claude-code\"\n\n[agents.alpha]\ntarget = \"work\"\n\n[agents.beta]\ntarget = \"home\"\n",
    );
    let mut app = sandbox.app(Coloring::On);
    let holds: Vec<_> = (0..MAX_LOADS)
        .map(|_| {
            let (job, held) = held("held");
            assert!(app.jobs.load(ScreenId::next(), job));
            held.started.recv().expect("the load starts");
            held
        })
        .collect();
    app.key(key(KeyCode::Down));
    let shown = main_lines(&mut app).join("\n");
    assert!(!shown.contains("(this agent)"), "{shown}");
    holds[0].release.send(()).expect("the load waits");
    wait_until(&mut app, |shown| shown.contains("home (this agent)"));
    assert!(
        !main_lines(&mut app)
            .join("\n")
            .contains("work (this agent)")
    );
}

#[test]
fn an_items_keys_work_from_the_main_pane() {
    use crate::testing::{notifier, open_main};

    let slack = "\n[mcp-servers.slack]\nurl = \"https://mcp.slack.com/mcp\"\nheaders.X-Tenant = \"{tenant}\"\n\n[mcp-servers.slack.inputs.tenant]\nrequired = true\n";
    // Each row: the key, whether it is typed in the tree, and what then shows in a pop-up.
    let rows = [
        ("s on the panel", 's', false, "Which values does it use?"),
        ("s on the tree", 's', true, "Which values does it use?"),
        ("r on the panel", 'r', false, "These keep it from running"),
        ("r on the tree", 'r', true, "These keep it from running"),
    ];
    for (row, letter, tree, shows) in rows {
        let sandbox = notifier(slack);
        sandbox.harness();
        if letter == 'r' {
            // A package that needs approval.
            let dir = sandbox.root.path().join("notifier");
            sandbox.load(&dir, "copy");
        }
        let mut app = sandbox.app(Coloring::On);
        crate::testing::select_row(&mut app, if letter == 'r' { "copy" } else { "notifier" });
        if tree {
            open_main(&mut app);
        }
        app.key(key(KeyCode::Char(letter)));
        wait_until(&mut app, |shown| shown.contains(shows));
        assert!(!app.stack.is_empty(), "{row}: a pop-up");
    }
}

#[test]
fn colors_mark_only_the_focus_and_states() {
    let sandbox = Sandbox::new();
    sandbox.project("plain", "");
    sandbox.project("other", "\n[env.NEEDED]\nrequired = true\n");
    sandbox.config("[targets.work]\nharness = \"claude-code\"\n");
    let mut app = sandbox.app(Coloring::On);
    let buffer = drawn(&mut app, 120, 40);
    let arrangement = crate::layout::arrange(Rect::new(0, 0, 120, 40), &app.panes.view(app.mode));
    let focused = arrangement.panels[2];
    let main = arrangement.main;
    // The rows of the titles that mark a current tab: the main pane's and the Targets panel's.
    let titles = [main.y, arrangement.panels[3].y];
    let on_border = |x: u16, y: u16| {
        (x == focused.x || x == focused.right() - 1 || y == focused.y || y == focused.bottom() - 1)
            && focused.contains((x, y).into())
    };
    let mut kinds = std::collections::BTreeSet::new();
    for y in 0..40 {
        for x in 0..120 {
            let cell = &buffer[(x, y)];
            if cell.fg == Color::Reset && cell.bg == Color::Reset {
                continue;
            }
            let kind = if on_border(x, y) && cell.fg == Color::Green {
                "the focused border"
            } else if titles.contains(&y) && cell.fg == Color::Green {
                "the current tab"
            } else if cell.bg == Color::Blue {
                "the selected row"
            } else if matches!(cell.fg, Color::Green | Color::Yellow | Color::Red) {
                "a state"
            } else {
                panic!("({x}, {y}) {:?} is colored: {cell:?}", cell.symbol());
            };
            kinds.insert(kind);
        }
    }
    assert_eq!(
        kinds.into_iter().collect::<Vec<_>>(),
        [
            "a state",
            "the current tab",
            "the focused border",
            "the selected row"
        ]
    );
}

/// The rows the pop-up of the console drawn on 80 by 24 takes, its border included.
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
    use crate::forms::target::TargetForm;
    use crate::forms::{Form, FormScreen};
    use crate::screens::confirm::ConfirmScreen;
    use crate::screens::message::{ErrorScreen, NoticeScreen};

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
            "a target form's first question",
            // Its heading, the title, is left out.
            Box::new(FormScreen::new("New target", Form::new(TargetForm))),
            8,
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
fn an_operations_questions_are_titled_by_its_change() {
    let sandbox = crate::testing::notifier(
        "\n[mcp-servers.slack]\nurl = \"https://mcp.slack.com/mcp\"\nheaders.X-Tenant = \"{tenant}\"\n\n[mcp-servers.slack.inputs.tenant]\nrequired = true\n",
    );
    let mut app = sandbox.app(Coloring::On);
    app.key(key(KeyCode::Char('s')));
    wait_until(&mut app, |shown| {
        shown.contains("Which values does it use?")
    });
    let shown = text(&drawn(&mut app, 120, 40));
    assert!(shown.contains("┏Set up notifier━"), "{shown}");
}

#[test]
fn a_tree_opened_for_another_project_shows_and_acts_on_that_project() {
    use crate::item::Open;
    use crate::testing::{app_in, main_lines};

    let sandbox = Sandbox::new();
    let here = sandbox.project("here", "\n[env.HERE_VAR]\nrequired = true\n");
    let other = sandbox.project("other", "\n[env.OTHER_VAR]\nrequired = true\n");
    let mut app = app_in(sandbox.context_in(&here), Coloring::On);
    idle(&mut app);
    // As a resume's blocker opens the tree of a project the Agents panel does not list.
    app.push(Box::new(Probe::new("blockers", &ProbeLog::default())));
    let probe = app.stack.last().expect("the probe").id;
    let reference = other.display().to_string();
    app.act(
        probe,
        crate::screen::Action::Open(Open::Agent {
            reference: reference.clone(),
            focus: None,
        }),
    );
    idle(&mut app);
    let shown = main_lines(&mut app).join("\n");
    assert!(shown.contains("OTHER_VAR"), "{shown}");
    assert!(!shown.contains("HERE_VAR"), "{shown}");
    app.key(key(KeyCode::Enter));
    assert_eq!(
        app.key(key(KeyCode::Char('d'))),
        Outcome::Handoff(crate::HandoffCommand::DryRun { reference })
    );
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

/// A pop-up whose load holds a channel of one: it sends once, says it is about to send again,
/// then waits in that send until the pop-up, and the receiver, are gone.
struct Holder {
    receiver: std::cell::RefCell<Option<std::sync::mpsc::Receiver<()>>>,
    about: std::sync::Mutex<Option<std::sync::mpsc::Sender<()>>>,
}

impl crate::screen::Screen for Holder {
    fn title(&self) -> Naming {
        "Holder".into()
    }

    fn keys(&self) -> Vec<crate::screen::KeyHint> {
        Vec::new()
    }

    fn draw(&self, _frame: &mut ratatui::Frame<'_>, _area: Rect, _styles: &crate::style::Styles) {}

    fn handle(&mut self, _key: KeyEvent) -> crate::screen::Action {
        crate::screen::Action::None
    }

    fn loaded(&mut self, _output: crate::jobs::JobOutput) {}

    fn reload(&self) -> Option<crate::jobs::Job> {
        let about = self.about.lock().expect("the signal").take()?;
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        *self.receiver.borrow_mut() = Some(receiver);
        Some(
            crate::jobs::Job::new(move |_cx| async move {
                sender.send(()).expect("the first send fills the channel");
                let _ = about.send(());
                // Waits until the receiver is dropped, however the job is cancelled.
                let _ = sender.send(());
                Ok(String::new())
            })
            .streaming(),
        )
    }
}

/// A [`Holder`], and the channel that says its stream is about to wait in its send.
fn holder() -> (Holder, std::sync::mpsc::Receiver<()>) {
    let (about, waiting) = std::sync::mpsc::channel();
    let holder = Holder {
        receiver: std::cell::RefCell::new(None),
        about: std::sync::Mutex::new(Some(about)),
    };
    (holder, waiting)
}

#[test]
fn closing_ends_a_stream_waiting_to_send() {
    let sandbox = Sandbox::new();
    let mut app = sandbox.app(Coloring::On);
    let (holder, waiting) = holder();
    app.push(Box::new(holder));
    waiting
        .recv()
        .expect("the stream is about to wait in its send");
    app.close(crate::testing::PATIENCE);
    assert!(!app.busy(), "its thread ended within the close");
}

#[test]
fn closing_ends_a_main_panes_stream_waiting_to_send() {
    let sandbox = Sandbox::new();
    let mut app = sandbox.app(Coloring::On);
    focus_panel(&mut app, Section::Harnesses);
    let (holder, waiting) = holder();
    let main = app
        .panes
        .main_mut()
        .expect("the main pane shows the harness");
    main.screen = Box::new(holder);
    let id = main.id;
    app.load(id);
    waiting
        .recv()
        .expect("the stream is about to wait in its send");
    app.close(crate::testing::PATIENCE);
    assert!(!app.busy(), "its thread ended within the close");
}
