//! The installation a new target of `pandra config setup AGENT` names: the harness row's
//! installation, the install offer under the download policy, and a pinned version or path that
//! no run can use.

use std::fs;
use std::sync::Arc;

use pandra_fs::NetworkMode;
use pandra_ops::{Answer, Question, config_setup};
use pandra_test_support::{HarnessFixture, Scenario, workspace_bin};

use super::target::{Terminal, claude_on_path, lists, skip};
use super::{select, text};
use crate::common::command_with_env;
use crate::scripted_prompter::ScriptedPrompter;

#[tokio::test]
async fn the_harness_row_shows_the_installation_runs_use() {
    // Each row: the configuration, a managed version, the version on PATH, and the harness's row.
    let rows = [
        (
            "PATH before a newer managed version, which harness list lists first",
            "",
            Some("2.1.317"),
            "2.1.311",
            "claude-code (2.1.311 on PATH)",
        ),
        (
            "a pinned version that is missing",
            "[harnesses.claude-code]\nversion = \"2.1.300\"\n",
            None,
            "2.1.311",
            "claude-code (not installed)",
        ),
    ];
    for (row, config, managed, on_path, expected) in rows {
        let terminal = Terminal::new(config).await;
        let scenario = |version: &str| Scenario {
            version: format!("{version} (Claude Code)"),
            ..Scenario::answer("ok")
        };
        let _managed = managed.map(|version| {
            let dir = terminal
                .fixture
                .temp()
                .path()
                .join("home/.local/share/pandra/harnesses/claude-code")
                .join(version);
            fs::create_dir_all(&dir).expect("create the version directory");
            HarnessFixture::install_managed(&dir, &scenario(version))
        });
        let _on_path = HarnessFixture::install(&terminal.bin(), &scenario(on_path));
        let prompter = Arc::new(ScriptedPrompter::new(
            vec![skip(), select(1), Answer::Back, select(0)],
            Vec::new(),
        ));

        config_setup(&terminal.cx(&prompter, None), "notifier".to_owned())
            .await
            .unwrap_or_else(|error| panic!("{row}: {error:?}"));

        assert_eq!(lists(&prompter)[2].1[0], expected, "{row}");
    }
}

/// A row of `the_install_offer_follows_the_download_policy`: its name, the configuration, the
/// network, the answer to the install question, the managed versions, and the closing steps.
type PolicyRow<'a> = (
    &'a str,
    &'a str,
    NetworkMode,
    Option<Answer>,
    &'a [&'a str],
    &'a [&'a str],
);

#[tokio::test]
async fn the_install_offer_follows_the_download_policy() {
    // Each row: the configuration, the network, the answer to the install question (`None` when
    // none is asked), the managed versions afterwards, and the closing steps.
    let use_it = "pandra config target use claude-code";
    let install = "pandra harness install claude-code";
    let rows: [PolicyRow<'_>; 3] = [
        (
            "installed after the setup",
            "",
            NetworkMode::Online,
            Some(Answer::Yes),
            &["2.1.317"],
            &[use_it],
        ),
        (
            "offline",
            "",
            NetworkMode::Offline,
            None,
            &[],
            &[use_it, install],
        ),
        (
            "manual downloads",
            "[harnesses]\ndownloads = \"manual\"\n",
            NetworkMode::Online,
            None,
            &[],
            &[use_it, install],
        ),
    ];
    for (row, config, network, offer, managed, steps) in rows {
        let terminal = Terminal::new(config).await;
        let asks_install = offer.is_some();
        // + New target, Claude Code, which is not installed, its own login, both defaults, Enter
        // at the name.
        let answers = [
            vec![skip(), select(1), select(0)],
            Vec::from_iter(offer),
            vec![select(0), select(0), select(0), text("")],
        ]
        .concat();
        let prompter = Arc::new(ScriptedPrompter::new(answers, Vec::new()));

        let document = config_setup(
            &terminal.cx_on(&prompter, None, network),
            "notifier".to_owned(),
        )
        .await
        .unwrap_or_else(|error| panic!("{row}: {error:?}"));

        let asked = prompter
            .asked()
            .iter()
            .any(|question| matches!(question, Question::Confirm { .. }));
        assert_eq!(asked, asks_install, "{row}");
        assert_eq!(terminal.managed(), managed, "{row}");
        let found: Vec<&str> = document
            .next_steps
            .iter()
            .filter_map(|step| step.command.as_deref())
            .collect();
        assert_eq!(found, steps, "{row}");
    }
}

#[tokio::test]
async fn a_missing_pinned_version_gets_the_runs_step() {
    let pin = "[harnesses.claude-code]\nversion = \"2.1.300\"\n";
    // Each row: the configuration; neither asks to install the newest release.
    let rows = [
        ("automatic downloads", pin.to_owned()),
        (
            "manual downloads",
            format!("[harnesses]\ndownloads = \"manual\"\n\n{pin}"),
        ),
    ];
    for (row, config) in rows {
        let terminal = Terminal::new(&config).await;
        // + New target, Claude Code, whose pinned version is missing, its own login, the model's
        // and the effort's defaults, Enter at the name.
        let prompter = Arc::new(ScriptedPrompter::new(
            vec![
                skip(),
                select(1),
                select(0),
                select(0),
                select(0),
                select(0),
                text(""),
            ],
            Vec::new(),
        ));
        let cx = terminal.cx(&prompter, None);

        let document = config_setup(&cx, "notifier".to_owned())
            .await
            .unwrap_or_else(|error| panic!("{row}: {error:?}"));

        assert!(
            prompter
                .asked()
                .iter()
                .all(|question| !matches!(question, Question::Confirm { .. })),
            "{row}: the newest release was offered"
        );
        let steps: Vec<&str> = document
            .next_steps
            .iter()
            .filter_map(|step| step.command.as_deref())
            .collect();
        assert_eq!(
            steps,
            [
                "pandra config target use claude-code",
                "pandra harness install claude-code@2.1.300"
            ],
            "{row}"
        );
        // The step, run as printed, installs the version the pin names.
        let args: Vec<&str> = steps[1].split(' ').skip(1).collect();
        let output = command_with_env(workspace_bin("pandra"), cx.env_vars())
            .args(&args)
            .env("PANDRA_TEST_HARNESS_RELEASES", terminal.server.base_url())
            .current_dir(cx.current_dir())
            .output()
            .expect("run pandra");
        assert!(
            output.status.success(),
            "{row}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(terminal.managed(), ["2.1.300"], "{row}");
    }
}

#[tokio::test]
async fn a_pin_no_run_can_use_is_refused() {
    let config = "[harnesses.claude-code]\nversion = \"2.1\"\n";
    let terminal = Terminal::new(config).await;
    // + New target, then Claude Code, whose pin is not an exact version.
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![skip(), select(1), select(0)],
        Vec::new(),
    ));

    let error = config_setup(&terminal.cx(&prompter, None), "notifier".to_owned())
        .await
        .expect_err("the pin is refused");

    assert_eq!(
        error.code(),
        pandra_protocol::ErrorCode::ConfigurationInvalid,
        "{error:?}"
    );
    assert!(
        prompter
            .asked()
            .iter()
            .all(|question| !matches!(question, Question::Confirm { .. })),
        "an install was offered"
    );
    assert_eq!(terminal.fixture.text(), config);
}

#[tokio::test]
async fn a_missing_pinned_path_gets_the_runs_step() {
    let terminal = Terminal::new("[harnesses.claude-code]\npath = \"/nonexistent/claude\"\n").await;
    // + New target, Claude Code, whose pinned program is missing, its own login, the model's and
    // the effort's defaults, Enter at the name.
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![
            skip(),
            select(1),
            select(0),
            select(0),
            select(0),
            select(0),
            text(""),
        ],
        Vec::new(),
    ));
    let cx = terminal.cx(&prompter, None);

    let document = config_setup(&cx, "notifier".to_owned())
        .await
        .expect("set up");

    assert!(
        prompter
            .asked()
            .iter()
            .all(|question| !matches!(question, Question::Confirm { .. })),
        "the newest release was offered"
    );
    let steps: Vec<&str> = document
        .next_steps
        .iter()
        .filter_map(|step| step.command.as_deref())
        .collect();
    assert_eq!(
        steps,
        [
            "pandra config target use claude-code",
            "pandra harness use claude-code --path PATH"
        ]
    );
    // The step, run as printed with a program of Claude Code in place of PATH.
    let claude = claude_on_path(&terminal);
    let program = claude.path_dir().join("claude");
    let args: Vec<String> = steps[1]
        .split(' ')
        .skip(1)
        .map(|word| {
            if word == "PATH" {
                program.to_string_lossy().into_owned()
            } else {
                word.to_owned()
            }
        })
        .collect();
    let output = command_with_env(workspace_bin("pandra"), cx.env_vars())
        .args(&args)
        .current_dir(cx.current_dir())
        .output()
        .expect("run pandra");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = terminal.fixture.text();
    assert!(
        text.contains(&format!("path = \"{}\"", program.display())),
        "{text}"
    );
}
