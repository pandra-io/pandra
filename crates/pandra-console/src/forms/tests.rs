use std::fs;
use std::path::{Path, PathBuf};

use pandra_ops::{Answer, Question, config_show_agent};
use pandra_protocol::{HarnessKind, LoginMethod, ShownCredential};
use pandra_test_support::assert_secret_absent;
use ratatui::crossterm::event::KeyCode;

use crate::app::App;
use crate::forms::mcp::{Assign, McpEdit, McpForm};
use crate::forms::picker::TargetPicker;
use crate::forms::secret::SecretForm;
use crate::forms::shared::Sharing;
use crate::forms::target::TargetForm;
use crate::forms::target::{CredentialSecret, TargetEdit, TargetField};
use crate::forms::variable::VariableForm;
use crate::forms::{Facts, Form, FormScreen, Kind, Row};
use crate::style::Coloring;
use crate::testing::{
    Sandbox, answer_field as answer, block_on, changes_heading, choose, drawn, idle, key, lines,
    popup_lines, popup_text, settle, shown, type_text, wait_until,
};
use crate::widgets::question::{Asked, Reply};

/// A value a test types, which must reach only the keychain.
const CANARY: &str = "tok-7f3a";

/// [`CANARY`] as the fake keychain's write carries it, in hexadecimal.
const CANARY_HEX: &str = "746f6b2d37663361";

/// Opens a form of `kind` titled `title` and waits for what its fields list.
fn open(app: &mut App, title: &str, kind: impl Kind + 'static) {
    app.push(Box::new(FormScreen::new(title, Form::new(kind))));
    settle(app);
}

/// Every path below `dir`, sorted.
fn listing(dir: &Path) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let mut dirs = vec![dir.to_owned()];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                dirs.push(path.clone());
            }
            paths.push(path);
        }
    }
    paths.sort();
    paths
}

/// From the agent's target picker to the save screen of a new target `work` whose credential is
/// a new secret `work-key` read from `WORK_KEY`.
fn new_target_with_new_secret(app: &mut App) {
    open(
        app,
        "Target",
        TargetPicker {
            agent: Some("notifier".to_owned()),
            current: None,
        },
    );
    choose(app, "+ New target");
    choose(app, "claude-code");
    choose(app, "anthropic api-key");
    choose(app, "+ New secret");
    answer(app, "work-key");
    choose(app, "Give its source");
    choose(app, "Environment variable");
    answer(app, "WORK_KEY");
    // The picker comes back with the new secret selected.
    choose(app, "work-key");
    answer(app, "");
    choose(app, "The model's default");
    answer(app, "work");
    choose(app, "work");
    wait_until(app, |shown| shown.contains("The same change from a shell"));
}

#[test]
fn a_new_target_with_a_new_secret_saves_in_one_edit() {
    let sandbox = Sandbox::new();
    sandbox.project("notifier", "");
    let file = sandbox.config("");
    let mut app = sandbox.app(Coloring::On);
    new_target_with_new_secret(&mut app);
    // A form takes every key, so the console's own are not listed.
    assert_eq!(
        lines(&drawn(&mut app, 160, 60))[59],
        "enter save · esc back · ↑↓ scroll"
    );
    let screen = shown(&mut app);
    // A command is cut between characters where it wraps.
    let unbroken: String = popup_text(&screen).split_whitespace().collect();
    for command in [
        "pandra config secret set work-key --env WORK_KEY",
        "pandra config target set work --harness claude-code --login api-key --secret work-key",
        "pandra config target use work --agent notifier",
    ] {
        let command: String = command.split_whitespace().collect();
        assert!(unbroken.contains(&command), "{command}: {screen}");
    }
    assert_eq!(
        fs::read_to_string(&file).expect("read"),
        "",
        "nothing before Enter"
    );
    app.key(key(KeyCode::Enter));
    settle(&mut app);
    let written = fs::read_to_string(&file).expect("read the configuration");
    for table in [
        "[secrets.work-key]",
        "[targets.work]",
        "[agents.\"notifier\"]",
    ] {
        assert!(written.contains(table), "{table}: {written}");
    }
    assert!(shown(&mut app).contains("Saved"));
}

#[test]
fn escape_on_the_outer_form_writes_nothing() {
    let sandbox = Sandbox::new();
    sandbox.project("notifier", "");
    let file = sandbox.config("");
    let data = sandbox.root.path().join("data");
    let mut app = sandbox.app(Coloring::On);
    let before = listing(&data);
    new_target_with_new_secret(&mut app);
    for _ in 0..30 {
        if app.stack.is_empty() {
            break;
        }
        app.key(key(KeyCode::Esc));
    }
    assert!(app.stack.is_empty(), "the form is closed");
    assert_eq!(fs::read_to_string(&file).expect("read"), "");
    assert_eq!(listing(&data), before);
}

#[test]
fn a_typed_value_goes_only_to_the_keychain() {
    let mut sandbox = Sandbox::new();
    let keychain = sandbox.keychain();
    let file = sandbox.config("");
    let mut app = sandbox.app(Coloring::On);
    let mut frames = Vec::new();
    open(&mut app, "New secret", SecretForm::default());
    answer(&mut app, "kc");
    choose(&mut app, "Type or paste the value");
    for c in CANARY.chars() {
        type_text(&mut app, &c.to_string());
        frames.push(shown(&mut app));
    }
    app.key(key(KeyCode::Enter));
    wait_until(&mut app, |shown| {
        shown.contains("The same change from a shell")
    });
    frames.push(shown(&mut app));
    assert!(
        frames
            .last()
            .is_some_and(|frame| frame.contains("pandra config secret set kc --keychain")),
        "{frames:?}"
    );
    app.key(key(KeyCode::Enter));
    settle(&mut app);
    frames.push(shown(&mut app));
    let writes = keychain.writes();
    assert_eq!(writes.len(), 1, "{writes:?}");
    assert!(writes[0].contains(CANARY_HEX), "{writes:?}");
    assert!(
        fs::read_to_string(file)
            .expect("read")
            .contains("[secrets.kc]")
    );
    for frame in &frames {
        assert!(!frame.contains(CANARY), "{frame}");
    }
    for dir in ["config", "data", "cache", "home"] {
        assert_secret_absent(&sandbox.root.path().join(dir), CANARY);
    }
}

#[test]
fn a_refused_save_writes_nothing() {
    let sandbox = Sandbox::new();
    let file = sandbox.config("");
    let data = sandbox.root.path().join("data");
    let mut app = sandbox.app(Coloring::On);
    let before = listing(&data);
    open(&mut app, "New target", TargetForm);
    choose(&mut app, "pi");
    // Pi's first credential, which needs a model.
    app.key(key(KeyCode::Down));
    app.key(key(KeyCode::Enter));
    choose(&mut app, "+ New secret");
    answer(&mut app, "pk");
    choose(&mut app, "Give its source");
    choose(&mut app, "Environment variable");
    answer(&mut app, "PK");
    choose(&mut app, "pk");
    answer(&mut app, "");
    choose(&mut app, "The model's default");
    answer(&mut app, "");
    wait_until(&mut app, |shown| {
        shown.contains("pi needs a model with a credential")
    });
    let screen = shown(&mut app);
    assert!(
        screen.contains("pi needs a model with a credential"),
        "{screen}"
    );
    // The form comes back on its last field, its other answers kept.
    assert!(screen.contains("Target name"), "{screen}");
    let rows = popup_lines(&mut app, 160, 60);
    assert!(
        rows.windows(2).any(|pair| pair == ["◇ Harness", "│ pi"]),
        "{rows:#?}"
    );
    assert_eq!(fs::read_to_string(&file).expect("read"), "");
    assert_eq!(listing(&data), before);
}

/// A File source is read as the command line reads `--file`: `~/` is the home directory and a
/// relative path the console's current directory, never the process's.
#[test]
fn a_file_source_is_read_as_the_command_line_reads_it() {
    // Each file's name holds a space, so the command quotes the path wherever the test runs.
    for (row, typed, under) in [
        (
            "tilde",
            "~/.config/acme/a token",
            "home/.config/acme/a token",
        ),
        ("relative", "a token", "a token"),
    ] {
        let sandbox = Sandbox::new();
        let file = sandbox.config("");
        let mut app = sandbox.app(Coloring::On);
        open(&mut app, "New secret", SecretForm::default());
        answer(&mut app, "tok");
        choose(&mut app, "Give its source");
        choose(&mut app, "File");
        answer(&mut app, typed);
        wait_until(&mut app, |shown| {
            shown.contains("The same change from a shell")
        });
        let path = sandbox.root.path().join(under);
        // A command is cut between characters where it wraps, so both sides drop the whitespace.
        let screen = shown(&mut app);
        let unbroken: String = popup_text(&screen).split_whitespace().collect();
        let command = format!("pandra config secret set tok --file '{}'", path.display());
        let command: String = command.split_whitespace().collect();
        assert!(unbroken.contains(&command), "{row}: {screen}");
        app.key(key(KeyCode::Enter));
        settle(&mut app);
        assert_eq!(
            fs::read_to_string(&file).expect("read"),
            format!("[secrets.tok]\nfile = {:?}\n", path.display().to_string()),
            "{row}"
        );
    }
}

#[test]
fn a_file_changed_before_enter_is_checked_again() {
    let sandbox = Sandbox::new();
    let file = sandbox.config("");
    let mut app = sandbox.app(Coloring::On);
    open(&mut app, "New secret", SecretForm::default());
    answer(&mut app, "tok");
    choose(&mut app, "Give its source");
    choose(&mut app, "Environment variable");
    answer(&mut app, "TOK");
    wait_until(&mut app, |shown| {
        shown.contains("The same change from a shell")
    });
    let edited = "[secrets.other]\nenv = \"OTHER\"\n";
    fs::write(&file, edited).expect("edit the configuration");
    app.key(key(KeyCode::Enter));
    wait_until(&mut app, |shown| {
        shown.contains("The configuration file changed; this is what the save writes now")
    });
    assert_eq!(fs::read_to_string(&file).expect("read"), edited);
    assert!(shown(&mut app).contains("  Secret tok (new)"));
}

#[test]
fn a_save_that_started_is_waited_for() {
    let mut sandbox = Sandbox::new();
    let keychain = sandbox.keychain();
    let file = sandbox.config("");
    let mut app = sandbox.app(Coloring::On);
    open(&mut app, "New secret", SecretForm::default());
    answer(&mut app, "kc");
    choose(&mut app, "Type or paste the value");
    answer(&mut app, "v1");
    wait_until(&mut app, |shown| {
        shown.contains("The same change from a shell")
    });
    keychain.hold();
    app.key(key(KeyCode::Enter));
    while !keychain.holding() {
        app.receive(std::time::Duration::from_millis(10));
    }
    // Escape while the keychain is written leaves nothing: the save's end is still shown.
    app.key(key(KeyCode::Esc));
    keychain.release();
    settle(&mut app);
    assert!(shown(&mut app).contains("Saved"), "{}", shown(&mut app));
    assert!(app.stack.is_empty());
    assert!(
        fs::read_to_string(file)
            .expect("read")
            .contains("[secrets.kc]")
    );
}

#[test]
fn cancelling_a_field_closes_the_whole_form_and_not_the_console() {
    use ratatui::crossterm::event::{KeyEvent, KeyModifiers};

    for (row, cancel) in [
        (
            "Ctrl-C",
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
        ),
        (
            "Ctrl-D",
            KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
        ),
    ] {
        let sandbox = Sandbox::new();
        sandbox.config("");
        let mut app = sandbox.app(Coloring::On);
        open(&mut app, "New target", TargetForm);
        choose(&mut app, "claude-code");
        choose(&mut app, "anthropic api-key");
        choose(&mut app, "+ New secret");
        // At the inner form's field.
        assert_eq!(app.key(cancel), crate::app::Outcome::Continue, "{row}");
        assert!(app.stack.is_empty(), "{row}");
    }
}

#[test]
fn a_small_terminal_still_takes_escape_at_a_field() {
    let sandbox = Sandbox::new();
    sandbox.config("");
    let mut app = sandbox.app(Coloring::On);
    open(&mut app, "New secret", SecretForm::default());
    drawn(&mut app, 50, 10);
    app.key(key(KeyCode::Esc));
    assert!(app.stack.is_empty());
}

#[test]
fn a_saves_warnings_show_in_the_bottom_line() {
    let sandbox = Sandbox::new();
    sandbox.config("");
    let mut app = sandbox.app(Coloring::On);
    open(&mut app, "New secret", SecretForm::default());
    answer(&mut app, "tok");
    choose(&mut app, "Give its source");
    choose(&mut app, "Environment variable");
    answer(&mut app, "NOT_SET_HERE");
    wait_until(&mut app, |shown| {
        shown.contains("The same change from a shell")
    });
    app.key(key(KeyCode::Enter));
    settle(&mut app);
    let screen = shown(&mut app);
    assert!(
        screen.contains("Saved") && screen.contains("NOT_SET_HERE"),
        "{screen}"
    );
}

#[test]
fn a_command_wider_than_the_screen_reads_as_one() {
    let sandbox = Sandbox::new();
    let agent = "a-notifier-whose-local-name-is-longer-than-the-screen-is-wide";
    sandbox.project(agent, "");
    sandbox.config("");
    let mut app = sandbox.app(Coloring::On);
    open(
        &mut app,
        "Target",
        TargetPicker {
            agent: Some(agent.to_owned()),
            current: None,
        },
    );
    choose(&mut app, "+ New target");
    choose(&mut app, "claude-code");
    choose(&mut app, "Use the harness's own login");
    answer(&mut app, "");
    choose(&mut app, "The model's default");
    answer(&mut app, "");
    choose(&mut app, "claude-code");
    wait_until(&mut app, |shown| {
        shown.contains("The same change from a shell")
    });
    let screen = popup_lines(&mut app, 82, 40);
    let heading = screen
        .iter()
        .position(|line| line == "The same change from a shell")
        .unwrap_or_else(|| panic!("no commands: {screen:#?}"));
    assert_eq!(
        screen[heading + 1..heading + 4],
        [
            "  pandra config target set claude-code --harness claude-code",
            "  pandra config target use claude-code --agent a-notifier-whose-local-name-i",
            "    s-longer-than-the-screen-is-wide",
        ]
    );
}

#[test]
fn a_pickers_filter_shows_in_the_bottom_line() {
    let sandbox = crate::testing::notifier("");
    sandbox.config(
        "[targets.claude]\nharness = \"claude-code\"\n\n[targets.work]\nharness = \"claude-code\"\n\n[agents.notifier]\ntarget = \"work\"\n",
    );
    let mut app = sandbox.app(crate::style::Coloring::On);
    crate::testing::open_main(&mut app);
    for _ in 0..30 {
        app.key(key(KeyCode::Up));
    }
    let at = crate::testing::main_lines(&mut app)
        .iter()
        .position(|line| line.trim_start().starts_with("Target"))
        .expect("the Target row");
    for _ in 0..at {
        app.key(key(KeyCode::Down));
    }
    app.key(key(KeyCode::Char(' ')));
    crate::testing::settle(&mut app);
    for c in "/cl".chars() {
        app.key(key(KeyCode::Char(c)));
    }
    let shown = crate::testing::lines(&crate::testing::drawn(&mut app, 120, 40));
    assert_eq!(
        shown.last().map(String::as_str),
        Some("filter: cl"),
        "{shown:#?}"
    );
    // Kept with Enter, the filter starts the line, before the picker's keys and without its `esc`.
    app.key(key(KeyCode::Enter));
    let shown = crate::testing::lines(&crate::testing::drawn(&mut app, 120, 40));
    let bottom = shown.last().cloned().unwrap_or_default();
    assert!(
        bottom.starts_with("filter: cl · esc clear  ↑↓ move"),
        "{bottom}"
    );
    assert!(!bottom.contains("esc back"), "{bottom}");
}

/// Sets the variable `var` of the agent `notifier` to `value` through its form, from the tree of
/// the agent's pane, and returns the bottom line once the save ended and the panels were read again.
fn set_variable(app: &mut App, var: &str, value: &str) -> String {
    crate::testing::open_main(app);
    for _ in 0..30 {
        app.key(key(KeyCode::Up));
    }
    let at = crate::testing::main_lines(app)
        .iter()
        .position(|line| line.trim_start_matches(['!', ' ']).starts_with(var))
        .unwrap_or_else(|| panic!("no row {var}"));
    for _ in 0..at {
        app.key(key(KeyCode::Down));
    }
    app.key(key(KeyCode::Enter));
    wait_until(app, |shown| shown.contains("How is it set?"));
    choose(app, "value");
    wait_until(app, |shown| shown.contains("Value"));
    crate::testing::type_text(app, value);
    app.key(key(KeyCode::Enter));
    wait_until(app, |shown| shown.contains("The same change from a shell"));
    app.key(key(KeyCode::Enter));
    crate::testing::idle(app);
    crate::testing::lines(&crate::testing::drawn(app, 160, 40))
        .pop()
        .unwrap_or_default()
}

#[test]
fn a_save_that_leaves_a_gap_says_saved() {
    let sandbox = crate::testing::notifier(
        "\n[env.FIRST]\nrequired = true\n\n[env.SECOND]\nrequired = true\n",
    );
    let _harness = sandbox.harness();
    let mut app = sandbox.app(Coloring::On);
    let line = set_variable(&mut app, "FIRST", "one");
    assert!(line.starts_with("Saved "), "{line}");
}

#[test]
fn a_form_that_clears_the_last_gap_says_ready() {
    let sandbox = crate::testing::notifier("\n[env.FIRST]\nrequired = true\n");
    let _harness = sandbox.harness();
    let mut app = sandbox.app(Coloring::On);
    let line = set_variable(&mut app, "FIRST", "one");
    assert!(
        line.starts_with("Saved: notifier is ready (r run)"),
        "{line}"
    );
}

#[test]
fn a_change_to_a_ready_agent_says_saved() {
    let sandbox = crate::testing::notifier("\n[env.OPTIONAL]\ndescription = \"x\"\n");
    let _harness = sandbox.harness();
    let mut app = sandbox.app(Coloring::On);
    let line = set_variable(&mut app, "OPTIONAL", "one");
    assert!(line.starts_with("Saved "), "{line}");
}

#[test]
fn a_pop_up_does_not_repeat_its_title() {
    let sandbox = Sandbox::new();
    sandbox.config("");
    let mut app = sandbox.app(Coloring::Off);
    open(&mut app, "New target", TargetForm);
    let rows = popup_lines(&mut app, 100, 30);
    assert!(
        rows.first().is_some_and(|row| row == "◆ Harness"),
        "{rows:#?}"
    );
    assert!(!rows.iter().any(|row| row == "New target"), "{rows:#?}");
}

#[test]
fn a_save_scrolls_no_further_than_its_end() {
    let sandbox = crate::testing::notifier("");
    let mut app = sandbox.app(Coloring::Off);
    new_target_with_new_secret(&mut app);
    for _ in 0..60 {
        app.key(key(KeyCode::Down));
    }
    let rows = popup_lines(&mut app, 100, 24);
    assert!(
        rows.last().is_some_and(|row| !row.is_empty()),
        "the last line stays at the bottom: {rows:#?}"
    );
}

#[test]
fn the_wheel_scrolls_a_forms_save_by_two_lines() {
    use ratatui::crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};

    let sandbox = crate::testing::notifier("");
    let mut app = sandbox.app(Coloring::Off);
    new_target_with_new_secret(&mut app);
    let before = popup_lines(&mut app, 60, 15);
    let inner = app.areas().popup.expect("the pop-up").1;
    app.mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: inner.x + 1,
        row: inner.y + 1,
        modifiers: KeyModifiers::NONE,
    });
    let after = popup_lines(&mut app, 60, 15);
    assert_eq!(after[0], before[2], "{before:#?}\n{after:#?}");
}

#[test]
fn a_save_shows_its_changes_in_the_parts_words() {
    let mut sandbox = Sandbox::new();
    let _keychain = sandbox.keychain();
    let file = sandbox.config("");
    let mut app = sandbox.app(Coloring::Off);
    open(&mut app, "New target", TargetForm);
    choose(&mut app, "claude-code");
    choose(&mut app, "anthropic api-key");
    choose(&mut app, "+ New secret");
    answer(&mut app, "anthropic-work");
    choose(&mut app, "Type or paste the value");
    answer(&mut app, CANARY);
    choose(&mut app, "anthropic-work");
    answer(&mut app, "");
    choose(&mut app, "The model's default");
    answer(&mut app, "work");
    wait_until(&mut app, |shown| {
        shown.contains("The same change from a shell")
    });

    let rows = popup_lines(&mut app, 80, 40);

    let heading = changes_heading(&rows, &file);
    assert_eq!(
        rows[heading.end..],
        [
            "  Secret anthropic-work (new)",
            "  + store  OS keychain",
            "  Target work (new)",
            "  + harness  claude-code",
            "  + login    api-key, secret anthropic-work",
            "",
            "The same change from a shell",
            "  pandra config secret set anthropic-work --keychain",
            "  pandra config target set work --harness claude-code --login api-key --se",
            "    cret anthropic-work",
        ],
        "{rows:#?}"
    );
}

#[test]
fn a_long_field_wraps_within_half_the_pop_up() {
    use pandra_ops::{ConfigChange, Scope, SetRequest, SetValue};

    let sandbox = Sandbox::new();
    let file = sandbox.config("");
    let mut app = sandbox.app(Coloring::Off);
    app.push(Box::new(crate::screens::save::SaveScreen::new(
        "Set",
        || {
            vec![ConfigChange::Set(SetRequest {
                scope: Scope::Root,
                key: "defaults.env.A_VARIABLE_WHOSE_NAME_IS_LONGER_THAN_HALF".to_owned(),
                value: SetValue::Text("eu".to_owned()),
            })]
        },
    )));
    wait_until(&mut app, |shown| {
        shown.contains("The same change from a shell")
    });

    let rows = popup_lines(&mut app, 80, 40);

    let changes = changes_heading(&rows, &file).end;
    // At 80 columns the pop-up is 78 wide: the field keeps to 33 of the 74 inside its padding,
    // after its mark, and its value stands beside its first row.
    assert_eq!(
        rows[changes..changes + 4],
        [
            "  Defaults",
            "  + variable A_VARIABLE_WHOSE_NAME_IS  \"eu\"",
            "    _LONGER_THAN_HALF",
            "",
        ],
        "{rows:#?}"
    );
}

#[test]
fn a_save_draws_a_value_escaped() {
    use pandra_ops::{ConfigChange, Scope, SetRequest, SetValue};

    let sandbox = Sandbox::new();
    let file = sandbox.config("");
    let mut app = sandbox.app(Coloring::Off);
    app.push(Box::new(crate::screens::save::SaveScreen::new(
        "Set",
        || {
            vec![ConfigChange::Set(SetRequest {
                scope: Scope::Root,
                key: "defaults.env.REGION".to_owned(),
                value: SetValue::Text("eu\u{1b}[2J".to_owned()),
            })]
        },
    )));
    wait_until(&mut app, |shown| {
        shown.contains("The same change from a shell")
    });

    let rows = popup_lines(&mut app, 80, 40);

    let changes = changes_heading(&rows, &file).end;
    assert_eq!(
        rows[changes..changes + 2],
        ["  Defaults", "  + variable REGION  \"eu\\u{1b}[2J\""],
        "{rows:#?}"
    );
}

#[test]
fn a_save_shows_a_long_value_whole() {
    use pandra_ops::{ConfigChange, Scope, SetRequest, SetValue};

    // A value of 252 characters whose last character changes.
    let long = "a".repeat(240);
    let sandbox = Sandbox::new();
    sandbox.config(&format!("[defaults.env]\nLONG = \"{long}END-OF-VALUE\"\n"));
    let mut app = sandbox.app(Coloring::Off);
    app.push(Box::new(crate::screens::save::SaveScreen::new(
        "Set",
        move || {
            vec![ConfigChange::Set(SetRequest {
                scope: Scope::Root,
                key: "defaults.env.LONG".to_owned(),
                value: SetValue::Text(format!("{long}END-OF-VALUX")),
            })]
        },
    )));
    wait_until(&mut app, |shown| {
        shown.contains("The same change from a shell")
    });

    // The value goes on in the rows under it, so its rows read as one without their spaces.
    let unbroken: String = popup_lines(&mut app, 80, 60)
        .concat()
        .split_whitespace()
        .collect();
    for end in ["END-OF-VALUE\"", "END-OF-VALUX\""] {
        assert!(unbroken.contains(end), "{end}: {unbroken}");
    }
}

#[test]
fn a_save_of_a_value_past_65_535_lines_scrolls_to_its_end() {
    use pandra_ops::{ConfigChange, Scope, SetRequest, SetValue};

    let sandbox = Sandbox::new();
    sandbox.config("");
    let mut app = sandbox.app(Coloring::Off);
    app.push(Box::new(crate::screens::save::SaveScreen::new(
        "Set",
        || {
            vec![ConfigChange::Set(SetRequest {
                scope: Scope::Root,
                key: "defaults.env.LONG".to_owned(),
                value: SetValue::Text(format!("{}END-OF-VALUE", "a".repeat(1_400_000))),
            })]
        },
    )));
    idle(&mut app);

    for _ in 0..100_000 {
        app.key(key(KeyCode::Down));
    }
    // The value wraps at 35 columns and the command at 50, together past 65,535 rows; the last
    // rows read the command's end, wherever they break it.
    let rows = popup_lines(&mut app, 60, 15);
    let unbroken: String = rows.concat().split_whitespace().collect();
    assert!(unbroken.contains("END-OF-VALUE"), "{rows:#?}");
}

/// The name the new secret's form proposes when the picker that `form`'s fields reach, after
/// `picks` answer the fields before it (a row's key, or a text), opens it with `+ New secret`.
fn proposed_secret(mut form: Form, facts: &Facts, picks: &[&str]) -> Option<String> {
    for pick in picks {
        let field = form.current(facts).expect("a field to answer");
        let reply = match &field.asked {
            Asked::Question(Question::Select { .. }) => Answer::Selected(vec![
                field
                    .rows
                    .iter()
                    .position(|row| *row == Row::Pick((*pick).to_owned()))
                    .unwrap_or_else(|| panic!("no row {pick}: {:?}", field.rows)),
            ]),
            _ => Answer::Text((*pick).to_owned()),
        };
        form.answer(facts, Reply::Answer(reply));
    }
    let picker = form.current(facts).expect("the picker");
    let new = picker
        .rows
        .iter()
        .position(|row| matches!(row, Row::New(_)))
        .unwrap_or_else(|| panic!("no + New row: {:?}", picker.rows));
    form.answer(facts, Reply::Answer(Answer::Selected(vec![new])));
    let name = form.current(facts).expect("the new secret's name");
    let Asked::Question(Question::Text {
        message, default, ..
    }) = name.asked
    else {
        panic!("the name is a text field: {:?}", name.asked);
    };
    assert_eq!(message, "Secret name");
    default
}

/// An MCP configuration's secret input `token`, opened from the server of `assign`'s agent, by
/// its reference and its identity.
fn token_edit(assign: Option<(&str, &str, &str)>) -> Form {
    Form::new(McpEdit {
        name: "acme-slack".to_owned(),
        input: "token".to_owned(),
        secret: true,
        current: None,
        format: None,
        assign: assign.map(|(agent, identity, server)| Assign {
            agent: agent.to_owned(),
            identity: identity.to_owned(),
            server: server.to_owned(),
        }),
        sharing: Sharing::default(),
    })
}

/// The login row of an Anthropic API key.
const API_KEY: &str = "anthropic api-key (ANTHROPIC_API_KEY)";

/// A row of [`a_new_secret_proposes_the_setup_s_name`]: the form that opens the new secret, the
/// secrets the file holds, the answers before the picker, and the name proposed.
struct Opener {
    name: &'static str,
    form: Form,
    taken: &'static [&'static str],
    picks: &'static [&'static str],
    proposed: &'static str,
}

/// The server `slack` of the agent `notifier`, whose input `token` takes a secret.
fn slack_server() -> pandra_protocol::PlannedMcpServer {
    let sandbox = Sandbox::new();
    sandbox.project(
        "notifier",
        "[mcp-servers.slack]\nurl = \"https://mcp.slack.com/mcp\"\nheaders.Authorization = \"{token}\"\n\n[mcp-servers.slack.inputs.token]\nsecret = true\nrequired = true\n",
    );
    sandbox.config("");
    let shown = block_on(config_show_agent(&sandbox.context(), "notifier".to_owned()))
        .expect("the agent's configuration");
    shown.servers[0].server.clone()
}

/// Facts whose file holds the secrets `taken`, and whose new Claude Code target is `work`.
fn facts_taking(taken: &[&str]) -> Facts {
    Facts {
        secrets: taken
            .iter()
            .map(|name| [(*name).to_owned(), "env".to_owned(), "TOK".to_owned()])
            .collect(),
        target_names: vec![(HarnessKind::ClaudeCode, "work".to_owned())],
        ..Facts::default()
    }
}

#[test]
fn a_new_secret_proposes_the_setup_s_name() {
    // A local project, which commands name `.`, and whose identity is its directory.
    let notifier = Some((".", "/work/notifier", "slack"));
    let rows = [
        Opener {
            name: "a new configuration's input",
            form: Form::new(McpForm::new(
                "notifier-slack".to_owned(),
                ".".to_owned(),
                "/work/notifier".to_owned(),
                &slack_server(),
            )),
            taken: &[],
            picks: &[],
            proposed: "notifier-slack-token",
        },
        Opener {
            name: "an assigned configuration's input",
            form: token_edit(notifier),
            taken: &[],
            picks: &[],
            proposed: "notifier-slack-token",
        },
        Opener {
            name: "the proposal taken",
            form: token_edit(notifier),
            taken: &["notifier-slack-token"],
            picks: &[],
            proposed: "notifier-slack-token-2",
        },
        Opener {
            name: "a configuration no agent uses",
            form: token_edit(None),
            taken: &[],
            picks: &[],
            proposed: "acme-slack-token",
        },
        Opener {
            name: "an agent's variable",
            form: Form::new(VariableForm {
                agent: ".".to_owned(),
                identity: "/work/notifier".to_owned(),
                var: "SLACK_CHANNEL".to_owned(),
                secret: true,
            }),
            taken: &[],
            picks: &[],
            proposed: "notifier-slack-channel",
        },
        Opener {
            name: "a new target, by the name it proposes",
            form: Form::new(TargetForm),
            taken: &[],
            picks: &["claude-code", API_KEY],
            proposed: "work-api-key",
        },
        Opener {
            name: "a target's credential",
            form: Form::new(TargetEdit {
                name: "home".to_owned(),
                harness: HarnessKind::ClaudeCode,
                field: TargetField::Credential,
                current: None,
                sharing: Sharing::default(),
            }),
            taken: &[],
            picks: &[API_KEY],
            proposed: "home-api-key",
        },
        Opener {
            name: "a target's credential secret",
            form: Form::new(CredentialSecret {
                name: "home".to_owned(),
                credential: ShownCredential {
                    login: LoginMethod::ApiKey,
                    provider: "anthropic".to_owned(),
                    variable: "ANTHROPIC_API_KEY".to_owned(),
                    secret: "old".to_owned(),
                },
                sharing: Sharing::default(),
            }),
            taken: &[],
            picks: &[],
            proposed: "home-api-key",
        },
    ];
    for row in rows {
        let facts = facts_taking(row.taken);
        assert_eq!(
            proposed_secret(row.form, &facts, row.picks).as_deref(),
            Some(row.proposed),
            "{}",
            row.name
        );
    }
}

#[test]
fn the_secrets_panel_s_new_secret_proposes_none() {
    let form = Form::new(SecretForm::default());
    let name = form.current(&Facts::default()).expect("the name");
    let Asked::Question(Question::Text { default, .. }) = name.asked else {
        panic!("the name is a text field: {:?}", name.asked);
    };
    assert_eq!(default, None);
}

#[test]
fn a_new_secret_asks_two_ways() {
    let mut sandbox = Sandbox::new();
    let _keychain = sandbox.keychain();
    sandbox.config("");
    let mut app = sandbox.app(Coloring::Off);
    open(&mut app, "New target", TargetForm);
    choose(&mut app, "claude-code");
    choose(&mut app, "anthropic api-key");
    choose(&mut app, "+ New secret");
    let screen = lines(&drawn(&mut app, 160, 60));
    let at = screen
        .iter()
        .position(|line| line.contains("◆ Secret name"))
        .unwrap_or_else(|| panic!("the name's question: {screen:#?}"));
    // The field follows its question, with no row of the form's title between them.
    assert!(screen[at + 1].contains("│ › "), "{screen:#?}");
    assert!(!screen.concat().contains("│ New secret"), "{screen:#?}");
    answer(&mut app, "");
    let screen = lines(&drawn(&mut app, 160, 60));
    let at = screen
        .iter()
        .position(|line| line.contains("◆ How do you want to provide it?"))
        .unwrap_or_else(|| panic!("the ways: {screen:#?}"));
    let ways: Vec<&str> = screen[at + 1..at + 3]
        .iter()
        .map(|line| {
            line.split(". ")
                .nth(1)
                .and_then(|row| row.split('┃').next())
                .expect("a numbered row in the pop-up")
                .trim_end()
        })
        .collect();
    assert_eq!(
        ways,
        ["Type or paste the value", "Give its source"],
        "{screen:#?}"
    );
    assert!(!screen.concat().contains("Use a variable"), "{screen:#?}");
}
