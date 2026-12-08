//! A setup's answers as a list of changes: checked for the save screen before anything is
//! written, and saved only over the file the check read.

use std::sync::Arc;

use pandra_ops::{
    Answer, ChangeGroup, Confirmations, Context, Interaction, Reviewed, SetupAnswers, SetupScope,
    ask_setup, check_setup, config_setup, finish_setup,
};
use pandra_protocol::{ErrorCode, Event, Phase};
use pandra_secrets::SecretValue;
use pandra_test_support::{FakeTool, ToolAnswer, ToolScenario};

use super::{Fixture, SAVED, keychain, select, text};
use crate::common::Recorder;
use crate::scripted_prompter::ScriptedPrompter;

/// The answers of `setup_asks_the_name_of_a_typed_value`: new values for `slack`, `T0123`, a typed
/// token named `my-token`, allowed, and the default target.
fn typed_answers() -> Arc<ScriptedPrompter> {
    Arc::new(ScriptedPrompter::new(
        vec![
            select(0),
            text("T0123"),
            select(0),
            select(0),
            text("my-token"),
            Answer::Yes,
            select(0),
        ],
        vec![SecretValue::new("v1".to_owned())],
    ))
}

/// The keychain's writes, the standard input of each `security -i`.
fn keychain_writes(security: &FakeTool) -> Vec<String> {
    security
        .calls()
        .into_iter()
        .filter(|call| call.argv.iter().any(|arg| arg == "-i"))
        .map(|call| call.stdin)
        .collect()
}

/// A setup of `notifier` asked with [`typed_answers`], and the review of a check of its changes.
async fn asked_and_checked(cx: &Context) -> (SetupAnswers, Vec<ChangeGroup>, Reviewed) {
    let answers = ask_setup(cx, "notifier".to_owned(), SetupScope::All)
        .await
        .expect("asked");
    let preview = check_setup(cx, &answers)
        .await
        .expect("checked")
        .preview
        .expect("a check has a preview");
    (answers, preview.changes, preview.reviewed)
}

#[tokio::test]
async fn the_answers_check_before_they_save() {
    let fixture = Fixture::new("").await;
    fixture.configure("");
    let security = keychain(&fixture);
    let cx = fixture.cx_keychain(typed_answers(), &security.path);

    let (answers, changes, reviewed) = asked_and_checked(&cx).await;

    assert_eq!(fixture.text(), "");
    assert_eq!(keychain_writes(&security), Vec::<String>::new());
    assert_eq!(
        super::headed(&changes),
        [
            ("Secret my-token (new)".to_owned(), vec!["store"]),
            (
                "MCP configuration notifier-slack (new)".to_owned(),
                vec!["tenant-id", "token"]
            ),
            ("Agent notifier".to_owned(), vec!["MCP server slack"]),
        ]
    );
    finish_setup(&cx, &answers, Some(reviewed))
        .await
        .expect("saved");
    assert_eq!(
        keychain_writes(&security),
        ["add-generic-password -s \"pandra\" -a \"my-token\" -X 7631\n"]
    );
}

#[tokio::test]
async fn a_reviewed_setup_refuses_a_changed_file() {
    let fixture = Fixture::new("").await;
    fixture.configure("");
    let security = keychain(&fixture);
    let cx = fixture.cx_keychain(typed_answers(), &security.path);
    let (answers, _, reviewed) = asked_and_checked(&cx).await;
    let appended = "[nested]\nmax-depth = 2\n";
    fixture.configure(appended);

    let error = finish_setup(&cx, &answers, Some(reviewed))
        .await
        .expect_err("refused");

    assert_eq!(error.code(), ErrorCode::ConfigurationChanged);
    assert_eq!(fixture.text(), appended);
    assert_eq!(keychain_writes(&security), Vec::<String>::new());
}

#[tokio::test]
async fn a_setup_builds_its_agent_once() {
    let fixture = Fixture::new("").await;
    fixture.configure("");
    let events = Arc::new(Recorder::default());
    // New values for the project's `slack`, a token from a command, and the default target.
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![
            select(0),
            text("T0123"),
            select(0),
            select(3),
            text("printf x"),
            select(0),
            text(""),
            Answer::Yes,
            select(0),
        ],
        Vec::new(),
    ));
    let cx = fixture
        .cx(Interaction::Terminal, Confirmations::Ask, Some(prompter))
        .with_events(Arc::<Recorder>::clone(&events));

    config_setup(&cx, ".".to_owned()).await.expect("set up");

    let builds = events
        .events()
        .into_iter()
        .filter(|event| {
            matches!(
                event,
                Event::Progress {
                    phase: Phase::Building,
                    ..
                }
            )
        })
        .count();
    assert_eq!(builds, 1);
}

#[tokio::test]
async fn a_setup_saves_only_the_allowance_it_showed() {
    let fixture = Fixture::new("").await;
    fixture.configure(SAVED);
    // `slack-work` for the server, allowed as its question shows it, and the default target.
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![select(0), Answer::Yes, select(0)],
        Vec::new(),
    ));
    let cx = fixture.terminal(&prompter, &[("SLACK_TOKEN", "tok")]);
    let answers = ask_setup(&cx, "notifier".to_owned(), SetupScope::All)
        .await
        .expect("asked");
    // Another command changes what the server would receive before the setup saves.
    let changed = SAVED.replace("T0123", "T9999");
    fixture.configure(&changed);

    let error = finish_setup(&cx, &answers, None)
        .await
        .expect_err("refused");

    assert_eq!(
        (error.code(), error.to_error_object().message.as_str()),
        (
            ErrorCode::ConfigurationChanged,
            "what an MCP server would receive changed since it was allowed"
        )
    );
    assert_eq!(fixture.text(), changed);
}

#[tokio::test]
async fn a_name_the_keychain_holds_is_saved_under_the_name_given_again() {
    let fixture = Fixture::new("").await;
    fixture.configure("");
    let dir = fixture.temp().path().join("held");
    std::fs::create_dir_all(&dir).expect("the keychain's directory");
    let security = FakeTool::install(
        &dir,
        "security",
        &ToolScenario::new([
            ToolAnswer::ok(
                &["find-generic-password", "-s", "pandra", "-a", "my-token"],
                "",
            ),
            ToolAnswer::fail(&["find-generic-password"], "security: not found\n", 44),
            ToolAnswer::ok(&["-i"], ""),
        ]),
    );
    // The answers of `setup_asks_the_name_of_a_typed_value`, then a free name once the keychain
    // is found to hold `my-token`.
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![
            select(0),
            text("T0123"),
            select(0),
            select(0),
            text("my-token"),
            Answer::Yes,
            select(0),
            text("other-token"),
        ],
        vec![SecretValue::new("v1".to_owned())],
    ));
    let cx = fixture.cx_keychain(prompter, &security.path);

    config_setup(&cx, "notifier".to_owned())
        .await
        .expect("set up");

    let text = fixture.text();
    assert!(
        text.contains("inputs.token = { secret = \"other-token\" }"),
        "{text}"
    );
    assert!(text.contains("[secrets.other-token]"), "{text}");
}

#[tokio::test]
async fn a_setup_whose_agent_moved_writes_nothing() {
    let fixture = Fixture::new("").await;
    fixture.configure("");
    let security = keychain(&fixture);
    let cx = fixture.cx_keychain(typed_answers(), &security.path);
    let (answers, _, reviewed) = asked_and_checked(&cx).await;
    // The name now holds a package with another server, as a pull of a newer revision moves a tag.
    fixture
        .rebuild("\n[mcp-servers.other]\nurl = \"https://other.example/mcp\"\n")
        .await;

    let error = finish_setup(&cx, &answers, Some(reviewed))
        .await
        .expect_err("refused");

    assert_eq!(error.code(), ErrorCode::DigestMismatch);
    assert_eq!(fixture.text(), "");
    assert_eq!(keychain_writes(&security), Vec::<String>::new());
}
