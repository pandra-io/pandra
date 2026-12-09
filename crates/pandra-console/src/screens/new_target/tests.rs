use std::fs;

use pandra_test_support::{FakeRelease, FakeReleaseServer};
use ratatui::crossterm::event::KeyCode;

use crate::app::App;
use crate::forms::picker::TargetPicker;
use crate::forms::{Form, FormScreen};
use crate::sections::Section;
use crate::style::Coloring;
use crate::testing::{
    Do, Sandbox, drawn, file, idle, key, panel_lines, popup_lines, popup_text, popup_title, settle,
    text, wait_until, walk,
};

/// The questions of a new target of Claude Code with its own login, both defaults, and the name
/// proposed, up to its save pop-up.
const OWN_LOGIN: &[(&str, Do)] = &[
    ("◆ Which harness does it use?", Do::Pick("claude-code")),
    (
        "◆ How does it log in?",
        Do::Pick("Use the harness's own login"),
    ),
    ("◆ Model", Do::Pick("claude-code's default")),
    ("◆ Effort", Do::Pick("The model's default")),
    ("◆ Target name", Do::Type("")),
];

/// Waits for the save pop-up, and returns its text with each wrapped command joined.
fn saving(app: &mut App) -> String {
    wait_until(app, |shown| shown.contains("The same change from a shell"));
    popup_text(&text(&drawn(app, 160, 60)))
        .split_whitespace()
        .collect()
}

/// Whether `shown`, without spaces, holds `command`.
fn holds(shown: &str, command: &str) -> bool {
    shown.contains(&command.split_whitespace().collect::<String>())
}

#[test]
fn n_asks_the_setups_questions() {
    let mut sandbox = Sandbox::new();
    let _keychain = sandbox.keychain();
    let config = sandbox.config("");
    let _claude = sandbox.harness();
    let mut app = sandbox.app_on(Section::Targets);

    app.key(key(KeyCode::Char('n')));
    wait_until(&mut app, |shown| {
        shown.contains("◆ Which harness does it use?")
    });
    assert_eq!(popup_title(&mut app, 160, 60), "New target");
    // The Targets panel's walk is for nothing else, so it has no `For` row.
    let rows = popup_lines(&mut app, 160, 60);
    assert!(!rows.iter().any(|row| row.starts_with("For")), "{rows:#?}");
    walk(&mut app, OWN_LOGIN);
    let shown = saving(&mut app);
    assert!(
        holds(
            &shown,
            "pandra config target set claude-code --harness claude-code"
        ),
        "{shown}"
    );
    app.key(key(KeyCode::Enter));
    settle(&mut app);
    idle(&mut app);
    assert_eq!(
        fs::read_to_string(&config).expect("read"),
        "[targets.claude-code]\nharness = \"claude-code\"\n"
    );

    // A second target, whose API key is typed.
    app.key(key(KeyCode::Char('n')));
    walk(
        &mut app,
        &[
            ("◆ Which harness does it use?", Do::Pick("claude-code")),
            ("◆ How does it log in?", Do::Pick("anthropic api-key")),
            (
                "◆ How do you want to provide it?",
                Do::Pick("Type or paste"),
            ),
            ("◆ Value to store in the OS keychain", Do::Type("tok-7f3a")),
            ("◆ Model", Do::Pick("claude-code's default")),
            ("◆ Effort", Do::Pick("The model's default")),
            ("◆ Target name", Do::Type("work")),
            ("◆ Secret name", Do::Type("")),
        ],
    );
    let shown = saving(&mut app);
    for command in [
        "pandra config target set work --harness claude-code",
        "pandra config set --target work --secret work-api-key env.ANTHROPIC_API_KEY",
    ] {
        assert!(holds(&shown, command), "{command}: {shown}");
    }
    assert!(
        holds(&shown, "+ login api-key, secret work-api-key"),
        "{shown}"
    );
}

#[test]
fn a_pickers_new_target_writes_its_choice_in_the_same_edit() {
    // Each row: the picker's agent, its title, the command that uses the target, and the table
    // that holds the choice.
    let rows = [
        (
            Some("notifier"),
            "Target of notifier",
            "pandra config target use claude-code --agent notifier",
            "[agents.\"notifier\"]\ntarget = \"claude-code\"\n",
        ),
        (
            None,
            "Default target",
            "pandra config target use claude-code",
            "[defaults]\ntarget = \"claude-code\"\n",
        ),
    ];
    for (agent, title, command, table) in rows {
        let sandbox = Sandbox::new();
        sandbox.project("notifier", "");
        let config = sandbox.config("");
        let _claude = sandbox.harness();
        let mut app = sandbox.app(Coloring::On);
        app.push(Box::new(FormScreen::new(
            title,
            Form::new(TargetPicker {
                agent: agent.map(str::to_owned),
                current: None,
            }),
        )));
        settle(&mut app);

        crate::testing::choose(&mut app, "+ New target");
        wait_until(&mut app, |shown| {
            shown.contains("◆ Which harness does it use?")
        });
        assert_eq!(popup_title(&mut app, 160, 60), "New target", "{title}");
        let rows = popup_lines(&mut app, 160, 60);
        assert_eq!(rows[0], format!("For  {title}"), "{rows:#?}");
        walk(&mut app, OWN_LOGIN);
        let shown = saving(&mut app);
        for command in [
            "pandra config target set claude-code --harness claude-code",
            command,
        ] {
            assert!(holds(&shown, command), "{title}: {command}: {shown}");
        }
        app.key(key(KeyCode::Enter));
        settle(&mut app);
        idle(&mut app);

        assert!(app.stack.is_empty(), "{title}: a pop-up is still open");
        let written = fs::read_to_string(&config).expect("read");
        for part in ["[targets.claude-code]\nharness = \"claude-code\"\n", table] {
            assert!(written.contains(part), "{title}: {part}: {written}");
        }
    }
}

#[test]
fn escape_at_the_first_question_goes_back_to_the_picker() {
    let sandbox = Sandbox::new();
    sandbox.project("notifier", "");
    let config = sandbox.config("");
    let _claude = sandbox.harness();
    let mut app = sandbox.app(Coloring::On);
    app.push(Box::new(FormScreen::new(
        "Target of notifier",
        Form::new(TargetPicker {
            agent: Some("notifier".to_owned()),
            current: None,
        }),
    )));
    settle(&mut app);
    crate::testing::choose(&mut app, "+ New target");
    wait_until(&mut app, |shown| {
        shown.contains("◆ Which harness does it use?")
    });

    app.key(key(KeyCode::Esc));
    idle(&mut app);
    wait_until(&mut app, |shown| shown.contains("◆ Target"));

    assert_eq!(popup_title(&mut app, 160, 60), "Target of notifier");
    let rows = popup_lines(&mut app, 160, 60);
    assert!(
        rows.iter().any(|row| row.contains("+ New target")),
        "{rows:#?}"
    );
    assert_eq!(fs::read_to_string(&config).expect("read"), "");
}

#[test]
fn the_install_runs_after_the_save() {
    let mut sandbox = Sandbox::new();
    let releases = FakeReleaseServer::start(
        "2.1.320",
        vec![FakeRelease::everywhere(
            "2.1.320",
            FakeReleaseServer::script_binary("2.1.320"),
        )],
    );
    sandbox.releases(&releases);
    sandbox.config("");
    let mut app = sandbox.app_on(Section::Targets);

    app.key(key(KeyCode::Char('n')));
    walk(
        &mut app,
        &[
            ("◆ Which harness does it use?", Do::Pick("claude-code")),
            ("after the save?", Do::Yes),
        ],
    );
    walk(&mut app, &OWN_LOGIN[1..]);
    saving(&mut app);
    app.key(key(KeyCode::Enter));
    // The install is part of the save's change, so `Saved` comes once it is done.
    wait_until(&mut app, |shown| {
        shown
            .lines()
            .last()
            .is_some_and(|line| line.starts_with("Saved"))
    });
    idle(&mut app);

    assert!(file(&sandbox).contains("[targets.claude-code]"));
    crate::testing::focus_panel(&mut app, Section::Harnesses);
    let rows = panel_lines(&mut app, Section::Harnesses);
    let claude = rows
        .iter()
        .find(|row| row.starts_with("claude-code"))
        .unwrap_or_else(|| panic!("{rows:#?}"));
    assert!(!claude.contains("not installed"), "{claude}");
}

#[test]
fn a_failed_install_closes_the_picker_and_shows_its_step() {
    let mut sandbox = Sandbox::new();
    let releases = FakeReleaseServer::start(
        "2.1.320",
        vec![FakeRelease::everywhere(
            "2.1.320",
            FakeReleaseServer::script_binary("2.1.320"),
        )],
    );
    for platform in [
        "darwin-arm64",
        "darwin-x64",
        "linux-x64",
        "linux-arm64",
        "linux-x64-musl",
        "linux-arm64-musl",
    ] {
        releases.corrupt_binary(platform);
    }
    sandbox.releases(&releases);
    sandbox.project("notifier", "");
    let config = sandbox.config("");
    let mut app = sandbox.app(Coloring::On);
    app.push(Box::new(FormScreen::new(
        "Target of notifier",
        Form::new(TargetPicker {
            agent: Some("notifier".to_owned()),
            current: None,
        }),
    )));
    settle(&mut app);
    crate::testing::choose(&mut app, "+ New target");
    walk(
        &mut app,
        &[
            ("◆ Which harness does it use?", Do::Pick("claude-code")),
            ("after the save?", Do::Yes),
        ],
    );
    walk(&mut app, &OWN_LOGIN[1..]);
    saving(&mut app);

    app.key(key(KeyCode::Enter));
    settle(&mut app);
    idle(&mut app);

    assert_eq!(app.stack.len(), 1, "the picker is still open");
    let shown: String = popup_text(&text(&drawn(&mut app, 160, 60)))
        .split_whitespace()
        .collect();
    for part in [
        "the settings were saved;",
        "pandra harness install claude-code",
    ] {
        assert!(holds(&shown, part), "{part}: {shown}");
    }
    let written = fs::read_to_string(&config).expect("read");
    assert_eq!(
        written,
        "[targets.claude-code]\nharness = \"claude-code\"\n\n[agents.\"notifier\"]\ntarget = \"claude-code\"\n"
    );
}

#[test]
fn a_refused_walk_shows_its_error() {
    let mut sandbox = Sandbox::new();
    sandbox.config("");
    sandbox.no_config();
    let mut app = sandbox.app_on(Section::Targets);

    app.key(key(KeyCode::Char('n')));
    wait_until(&mut app, |shown| {
        popup_text(shown)
            .contains("--no-config cannot be combined with a command that writes the configuration")
    });
    assert!(!text(&drawn(&mut app, 160, 60)).contains("Which harness does it use?"));
    assert_eq!(file(&sandbox), "");
}
