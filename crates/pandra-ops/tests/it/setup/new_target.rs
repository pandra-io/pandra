//! The new-target operation that `config setup` and the console both ask: `ask_new_target`,
//! checked with `check_new_target`, then saved and installed with `finish_new_target`, writing
//! beside the target what opened it.

use std::sync::Arc;

use pandra_ops::{
    Answer, Confirmations, Interaction, NewTargetFor, Question, ask_new_target, check_new_target,
    finish_new_target,
};
use pandra_protocol::ErrorCode;
use pandra_secrets::SecretValue;

use super::target::{Terminal, claude_on_path};
use super::{select, text};
use crate::scripted_prompter::ScriptedPrompter;
use crate::setup_common::Fixture;

/// Claude Code with its own login, the model's and the effort's defaults, and Enter at the name.
fn own_login() -> Arc<ScriptedPrompter> {
    Arc::new(ScriptedPrompter::new(
        vec![select(0), select(0), select(0), select(0), text("")],
        Vec::new(),
    ))
}

#[tokio::test]
async fn a_new_target_is_written_for_what_opened_it() {
    let target = "[targets.claude-code]\nharness = \"claude-code\"\n";
    // Each row: what opened the walk, and the file after the save.
    let rows = [
        (
            "agent",
            NewTargetFor::Agent("notifier".to_owned()),
            format!("{target}\n[agents.\"notifier\"]\ntarget = \"claude-code\"\n"),
        ),
        (
            "defaults",
            NewTargetFor::Defaults,
            format!("[defaults]\ntarget = \"claude-code\"\n\n{target}"),
        ),
        ("nothing", NewTargetFor::Nothing, target.to_owned()),
    ];
    for (row, used_for, expected) in rows {
        let terminal = Terminal::new("").await;
        let _claude = claude_on_path(&terminal);
        let cx = terminal.cx(&own_login(), None);

        let answers = ask_new_target(&cx, used_for)
            .await
            .unwrap_or_else(|error| panic!("{row}: {error:?}"));
        check_new_target(&cx, &answers)
            .await
            .unwrap_or_else(|error| panic!("{row}: {error:?}"));
        assert_eq!(terminal.fixture.text(), "", "{row}: the check wrote");
        finish_new_target(&cx, &answers, None)
            .await
            .unwrap_or_else(|error| panic!("{row}: {error:?}"))
            .installed
            .unwrap_or_else(|error| panic!("{row}: {error:?}"));

        assert_eq!(terminal.fixture.text(), expected, "{row}");
    }
}

#[tokio::test]
async fn the_install_question_says_after_the_save() {
    let terminal = Terminal::new("").await;
    // Claude Code, which is not installed, yes, its own login, both defaults, Enter at the name.
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![
            select(0),
            Answer::Yes,
            select(0),
            select(0),
            select(0),
            text(""),
        ],
        Vec::new(),
    ));
    let cx = terminal.cx(&prompter, None);

    let answers = ask_new_target(&cx, NewTargetFor::Nothing)
        .await
        .expect("asked");
    let confirms: Vec<String> = prompter
        .asked()
        .into_iter()
        .filter_map(|question| match question {
            Question::Confirm { message, .. } => Some(message),
            _ => None,
        })
        .collect();
    assert_eq!(
        confirms,
        ["Install the latest (2.1.317, about 0 MB) after the save?"]
    );
    assert_eq!(terminal.managed(), Vec::<String>::new());
    finish_new_target(&cx, &answers, None)
        .await
        .expect("saved")
        .installed
        .expect("installed");

    assert_eq!(terminal.managed(), ["2.1.317"]);
    assert_eq!(
        terminal.fixture.text(),
        "[targets.claude-code]\nharness = \"claude-code\"\n"
    );
}

#[tokio::test]
async fn a_failed_install_comes_after_the_whole_save() {
    let terminal = Terminal::new("").await;
    for platform in [
        "darwin-arm64",
        "darwin-x64",
        "linux-x64",
        "linux-arm64",
        "linux-x64-musl",
        "linux-arm64-musl",
    ] {
        terminal.server.corrupt_binary(platform);
    }
    // Claude Code, which is not installed, yes, its own login, both defaults, Enter at the name.
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![
            select(0),
            Answer::Yes,
            select(0),
            select(0),
            select(0),
            text(""),
        ],
        Vec::new(),
    ));
    let cx = terminal.cx(&prompter, None);
    let answers = ask_new_target(&cx, NewTargetFor::Agent("notifier".to_owned()))
        .await
        .expect("asked");

    let saved = finish_new_target(&cx, &answers, None).await.expect("saved");

    let error = saved
        .installed
        .expect_err("the install fails")
        .to_error_object();
    assert!(
        error.message.starts_with("the settings were saved; "),
        "{}",
        error.message
    );
    let steps: Vec<Option<&str>> = error
        .remediation
        .iter()
        .map(|step| step.command.as_deref())
        .collect();
    assert_eq!(steps, [Some("pandra harness install claude-code")]);
    assert_eq!(terminal.managed(), Vec::<String>::new());
    assert_eq!(
        terminal.fixture.text(),
        "[targets.claude-code]\nharness = \"claude-code\"\n\n[agents.\"notifier\"]\ntarget = \"claude-code\"\n"
    );
}

#[tokio::test]
async fn a_cancel_at_the_first_question_writes_nothing() {
    let terminal = Terminal::new("").await;
    let _claude = claude_on_path(&terminal);
    let keychain = terminal.keychain();
    let prompter = Arc::new(ScriptedPrompter::new(vec![Answer::Back], Vec::new()));

    let error = ask_new_target(
        &terminal.cx(&prompter, Some(&keychain)),
        NewTargetFor::Nothing,
    )
    .await
    .expect_err("cancelled");

    assert_eq!(error.code(), ErrorCode::Interrupted);
    assert_eq!(terminal.fixture.text(), "");
    assert_eq!(keychain.calls().len(), 0);
}

#[tokio::test]
async fn a_typed_credential_is_stored_once_saved() {
    let terminal = Terminal::new("").await;
    let _claude = claude_on_path(&terminal);
    let keychain = terminal.keychain();
    // Claude Code, anthropic api-key, Type or paste the value, both defaults, Enter at the
    // target's name and at the secret's.
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![
            select(0),
            select(1),
            select(0),
            select(0),
            select(0),
            text(""),
            text(""),
        ],
        vec![SecretValue::new("tok-7f3a".to_owned())],
    ));
    let cx = terminal.cx(&prompter, Some(&keychain));
    let stored = || {
        keychain
            .calls()
            .into_iter()
            .filter(|call| call.argv[1] == "-i")
            .count()
    };

    let answers = ask_new_target(&cx, NewTargetFor::Nothing)
        .await
        .expect("asked");
    check_new_target(&cx, &answers).await.expect("checked");
    assert_eq!(stored(), 0, "the check stored the value");
    finish_new_target(&cx, &answers, None).await.expect("saved");

    assert_eq!(stored(), 1);
    assert_eq!(
        terminal.fixture.text(),
        "[targets.claude-code]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = { secret = \"claude-code-api-key\" }\n\n\
         [secrets.claude-code-api-key]\nkeychain = { service = \"pandra\", account = \"claude-code-api-key\" }\n"
    );
}

#[tokio::test]
async fn a_new_source_is_read_by_the_save_alone() {
    let terminal = Terminal::new("").await;
    let _claude = claude_on_path(&terminal);
    let marker = terminal.fixture.temp().path().join("reads");
    let command = format!("echo read >> '{}'; printf x", marker.display());
    // Claude Code, anthropic api-key, a command as its source, both defaults, Enter at the
    // target's name and at the secret's.
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![
            select(0),
            select(1),
            select(0),
            select(3),
            text(&command),
            select(0),
            select(0),
            text(""),
            text(""),
        ],
        Vec::new(),
    ));
    let cx = terminal.cx(&prompter, None);
    let reads = || std::fs::read_to_string(&marker).unwrap_or_default();

    let answers = ask_new_target(&cx, NewTargetFor::Nothing)
        .await
        .expect("asked");
    check_new_target(&cx, &answers).await.expect("checked");
    assert_eq!(reads(), "", "read before the save");
    finish_new_target(&cx, &answers, None).await.expect("saved");

    assert_eq!(reads(), "read\n");
    assert!(
        terminal
            .fixture
            .text()
            .contains("[secrets.claude-code-api-key]\ncommand = "),
        "{}",
        terminal.fixture.text()
    );
}

#[tokio::test]
async fn a_new_target_needs_a_terminal() {
    let fixture = Fixture::new("").await;
    fixture.configure("");
    let error = ask_new_target(
        &fixture.cx(Interaction::NonInteractive, Confirmations::Ask, None),
        NewTargetFor::Nothing,
    )
    .await
    .expect_err("no terminal")
    .to_error_object();
    assert_eq!(error.code, ErrorCode::UsageError);
    assert_eq!(
        error.message,
        "a new target's questions need a terminal; use `pandra config target set`"
    );
    assert_eq!(fixture.text(), "");
}
