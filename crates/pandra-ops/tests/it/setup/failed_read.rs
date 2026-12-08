//! A guided setup whose source cannot be read for another reason than a missing value: it asks for
//! the source again instead of ending, and its build's phase is over before any question ends it.

use std::fs;
use std::sync::{Arc, Mutex};

use pandra_ops::{Answer, Confirmations, EventSink, Interaction, Question, config_setup};
use pandra_protocol::{ErrorCode, Event, Phase};
use pandra_test_support::{FakeTool, store_tool_scenario};

use super::{select, text};
use crate::scripted_prompter::ScriptedPrompter;
use crate::setup_common::Fixture;

const COMMAND: &str = "token: Command that prints the value (e.g. pass show api-key)";

const REASON: &str =
    "`false` failed (exit 1), so secret \"notifier-slack-token\" could not be read";

/// The server's choice and tenant, then the token from a command that fails.
fn up_to_the_failing_command() -> Vec<Answer> {
    vec![
        select(0),
        text("T0123"),
        select(0),
        select(3),
        text("false"),
    ]
}

/// Each line question for the command, as its message, the text its field starts with, and the
/// refusal its framing carries; no hidden value is asked, so each question has its framing.
fn command_questions(prompter: &ScriptedPrompter) -> Vec<(String, String, Option<String>)> {
    prompter
        .asked()
        .into_iter()
        .zip(prompter.framings())
        .filter_map(|(question, framing)| match question {
            Question::Text {
                message, initial, ..
            } if message.ends_with(COMMAND) => Some((
                message,
                initial,
                framing.and_then(|framing| framing.refused),
            )),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_source_that_fails_is_asked_again_with_the_reason() {
    let fixture = Fixture::new("").await;
    fixture.configure("");
    let mut answers = up_to_the_failing_command();
    // The command again, corrected; the header as it is, the default name, allowed, and the
    // target question's default.
    answers.extend([
        text("printf dummy-token"),
        select(0),
        text(""),
        Answer::Yes,
        select(0),
    ]);
    let prompter = Arc::new(ScriptedPrompter::new(answers, Vec::new()));

    config_setup(
        &fixture.cx(
            Interaction::Terminal,
            Confirmations::Ask,
            Some(Arc::<ScriptedPrompter>::clone(&prompter)),
        ),
        "notifier".to_owned(),
    )
    .await
    .expect("set up");

    assert_eq!(
        command_questions(&prompter),
        [
            (COMMAND.to_owned(), String::new(), None),
            (
                COMMAND.to_owned(),
                "false".to_owned(),
                Some(REASON.to_owned())
            ),
        ]
    );
    let text = fixture.text();
    assert!(
        text.contains("[secrets.notifier-slack-token]\ncommand = \"printf dummy-token\""),
        "{text}"
    );
}

#[tokio::test]
async fn going_back_from_a_source_asked_again_reaches_its_kind() {
    let fixture = Fixture::new("").await;
    fixture.configure("");
    let mut answers = up_to_the_failing_command();
    // Back from the command asked again, then a command that works, the header as it is, the
    // default name, allowed, and the target question's default.
    answers.extend([
        Answer::Back,
        select(3),
        text("printf dummy-token"),
        select(0),
        text(""),
        Answer::Yes,
        select(0),
    ]);
    let prompter = Arc::new(ScriptedPrompter::new(answers, Vec::new()));

    config_setup(
        &fixture.cx(
            Interaction::Terminal,
            Confirmations::Ask,
            Some(Arc::<ScriptedPrompter>::clone(&prompter)),
        ),
        "notifier".to_owned(),
    )
    .await
    .expect("set up");

    // The question after the one gone back from is the list of kinds, on the command's row.
    let asked = prompter.asked();
    let at = asked
        .iter()
        .enumerate()
        .filter(|(_, question)| matches!(question, Question::Text { message, .. } if message == COMMAND))
        .map(|(at, _)| at)
        .nth(1)
        .expect("the command asked again");
    let Question::Select {
        message, checked, ..
    } = &asked[at + 1]
    else {
        panic!("not a list: {:?}", asked[at + 1]);
    };
    assert_eq!(
        (message.as_str(), checked.as_slice()),
        ("token: Where is the value?", &[3][..])
    );
    let text = fixture.text();
    assert!(
        text.contains("[secrets.notifier-slack-token]\ncommand = \"printf dummy-token\""),
        "{text}"
    );
}

// A Bitwarden that wants a session the user exports in a shell, which the running setup cannot
// read, says so with its steps, so the user chooses another source.
#[tokio::test]
async fn a_store_that_wants_an_exported_session_says_the_setup_cannot_read_it() {
    let fixture = Fixture::new("").await;
    fixture.configure("");
    let bin = fixture.temp().path().join("bin");
    fs::create_dir_all(&bin).expect("the bin directory");
    FakeTool::install(&bin, "bw", &store_tool_scenario("bw-get"));
    let path = format!("{}:/usr/bin:/bin", bin.display());
    // The tenant, then the token from a Bitwarden item; back from it asked again, then a command.
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![
            select(0),
            text("T0123"),
            select(0),
            select(1),
            text("github-token"),
            Answer::Back,
            select(3),
            text("printf dummy-token"),
            select(0),
            text(""),
            Answer::Yes,
            select(0),
        ],
        Vec::new(),
    ));

    config_setup(
        &fixture.cx_with(
            Interaction::Terminal,
            Confirmations::Ask,
            Some(Arc::<ScriptedPrompter>::clone(&prompter)),
            &[("PATH", &path)],
        ),
        "notifier".to_owned(),
    )
    .await
    .expect("set up");

    let refused: Vec<String> = prompter
        .framings()
        .into_iter()
        .filter_map(|framing| framing.and_then(|framing| framing.refused))
        .collect();
    assert_eq!(
        refused,
        [
            "Bitwarden is locked, so secret \"notifier-slack-token\" could not be read\nTo unlock it, then run the export line it prints:\n  bw unlock\nA session exported in another shell reaches only a setup started from that shell: choose another source, or run the setup again from there"
        ]
    );
}

/// Keeps every event.
#[derive(Debug, Default)]
struct Events(Mutex<Vec<Event>>);

impl EventSink for Events {
    fn emit(&self, event: Event) {
        self.0.lock().expect("the events").push(event);
    }
}

// A setup that a question ends shows its build done: the build's phase ends before the questions.
#[tokio::test]
async fn a_setup_ends_its_build_phase_before_asking() {
    let fixture = Fixture::new("").await;
    fixture.configure("");
    let events = Arc::new(Events::default());
    let prompter = Arc::new(ScriptedPrompter::new(vec![Answer::Cancelled], Vec::new()));
    let cx = fixture
        .cx(Interaction::Terminal, Confirmations::Ask, Some(prompter))
        .with_events(Arc::<Events>::clone(&events));

    // The project directory, which the setup builds.
    let error = config_setup(&cx, ".".to_owned())
        .await
        .expect_err("cancelled");

    assert_eq!(error.code(), ErrorCode::Interrupted);
    let phases: Vec<Event> = events
        .0
        .lock()
        .expect("the events")
        .iter()
        .filter(|event| matches!(event, Event::Progress { .. } | Event::PhaseEnded))
        .cloned()
        .collect();
    assert_eq!(
        phases,
        [
            Event::Progress {
                phase: Phase::Building,
                subject: Some("notifier 0.1.0".to_owned()),
            },
            Event::PhaseEnded,
        ]
    );
}
