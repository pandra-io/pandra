//! A member's step that asks the user: a case of its `ask-user` that matches the output of a turn
//! stops the quest before the step's checks and its `next`, waiting for an answer.

use pandra_ops::{QuestRequest, QuestWaitRequest, RemoveOnExit, quest_wait};
use pandra_protocol::{CommandLine, ErrorCode, Event, QuestNotice, QuestOutcome};
use pandra_state::Sessions;
use pandra_test_support::{Reply, Scenario};
use serde_json::json;

use crate::common::guild::GuildFixture;

use super::{Ran, SENT_BACK, quest, quest_fixture_playing, request};

/// A schema with the `status` that `ask-user` reads.
const STATUS: &str = r#"{"type":"object","properties":{"status":{"type":"string"}}}"#;

/// A quest `asks`: `plan` asks the user when its status is `questions`, checked by `review`,
/// then `implement`.
const ASKS: &str = r#"[[steps]]
name = "plan"
member = "writer"
output-schema = "schemas/status.json"
prompt = "Plan: ${{ quest.prompt }}"
ask-user = [{ when = { output.status = "questions" } }]

[[steps.checks]]
name = "review"
member = "writer"
prompt = "Review: ${{ steps.previous.output }}"

[[steps]]
name = "implement"
member = "writer"
prompt = "Implement: ${{ steps.previous.output }}"
"#;

fn status(status: &str) -> Reply {
    Reply::Structured(json!({ "status": status }))
}

fn approved() -> Reply {
    Reply::Structured(json!({ "approved": true, "findings": [], "notes": "" }))
}

fn refused() -> Reply {
    Reply::Structured(json!({
        "approved": false,
        "findings": [{ "priority": 1, "message": "Ask." }],
        "notes": "",
    }))
}

/// A locked guild whose quest `asks` has the quest file `quest`, with the fake Claude Code
/// answering by `replies`.
async fn fixture(replies: &[(&str, Reply)], quest: &str) -> GuildFixture {
    let fixture = quest_fixture_playing(&Scenario::choosing(replies)).await;
    fixture.write_schema("asks", "status.json", STATUS);
    fixture.write_guild(&fixture.write_quest("asks", quest));
    fixture.lock().await;
    fixture
}

/// Each step or check that started a turn, with the turn.
fn runs(ran: &Ran) -> Vec<(String, u32)> {
    ran.events
        .iter()
        .filter_map(|event| match event {
            Event::Quest(QuestNotice::RunStarted { step, turn, .. }) => Some((step.clone(), *turn)),
            _ => None,
        })
        .collect()
}

/// The steps the quest's `ask_user` notices name.
fn asked(ran: &Ran) -> Vec<String> {
    ran.events
        .iter()
        .filter_map(|event| match event {
            Event::Quest(QuestNotice::AskedUser { step }) => Some(step.clone()),
            _ => None,
        })
        .collect()
}

/// The quest's own answer's data: its untagged `answer` event.
fn output(ran: &Ran) -> Option<serde_json::Value> {
    ran.events.iter().find_map(|event| match event {
        Event::Answer(answer) => answer.data.clone(),
        _ => None,
    })
}

#[tokio::test]
async fn a_step_that_asks_the_user_stops_before_its_checks() {
    let fixture = fixture(&[("Plan: ", status("questions")), ("", approved())], ASKS).await;

    let ran = quest(&fixture.context(), request("asks")).await;

    assert_eq!(
        ran.outcome.result.outcome,
        QuestOutcome::InputRequired,
        "{:?}",
        ran.events
    );
    assert_eq!(ran.outcome.exit_code(), 0);
    assert_eq!(output(&ran), Some(json!({ "status": "questions" })));
    assert_eq!(asked(&ran), ["plan"]);
    assert_eq!(
        runs(&ran),
        [("plan".to_owned(), 1)],
        "neither review nor implement"
    );
    let id = ran.outcome.result.quest_id.expect("an ID");
    let waiting = ran.outcome.waiting.expect("the quest waits");
    assert_eq!(waiting.step, "plan");
    assert_eq!(
        waiting.resume,
        CommandLine::new([
            "pandra".to_owned(),
            "--config-file".to_owned(),
            fixture.config_file().display().to_string(),
            "quest".to_owned(),
            "resume".to_owned(),
            id.short(),
            "--prompt".to_owned(),
            "TEXT".to_owned(),
        ])
    );
    assert_eq!(ran.outcome.work, None);
}

#[tokio::test]
async fn a_step_without_checks_that_asks_the_user_stops() {
    // A quest whose `next` ran would complete.
    let quest_file = r#"[[steps]]
name = "plan"
member = "writer"
output-schema = "schemas/status.json"
prompt = "Plan: ${{ quest.prompt }}"
ask-user = [{ when = { output.status = "questions" } }]
next = [{ when = { output.status = "questions" }, to = "end" }]

[[steps]]
name = "implement"
member = "writer"
prompt = "Implement: ${{ steps.previous.output }}"
"#;
    let fixture = fixture(&[("Plan: ", status("questions"))], quest_file).await;

    let ran = quest(&fixture.context(), request("asks")).await;

    assert_eq!(
        ran.outcome.result.outcome,
        QuestOutcome::InputRequired,
        "{:?}",
        ran.events
    );
    assert_eq!(runs(&ran), [("plan".to_owned(), 1)]);
}

#[tokio::test]
async fn a_missing_ask_user_field_fails_the_quest() {
    let quest_file = ASKS.replace(
        "output.status = \"questions\"",
        "output.state = \"questions\"",
    );
    let fixture = fixture(&[("Plan: ", status("done")), ("", approved())], &quest_file).await;

    let ran = quest(&fixture.context(), request("asks")).await;

    let error = ran.error().expect("the field is missing");
    assert_eq!(error.code, ErrorCode::QuestFieldMissing, "{error:?}");
    assert_eq!(
        error.details,
        Some(json!({ "step": "plan", "field": "state" }))
    );
    assert_eq!(ran.outcome.result.outcome, QuestOutcome::Failed);
    assert_eq!(
        runs(&ran),
        [("plan".to_owned(), 1)],
        "the check never starts"
    );
}

#[tokio::test]
async fn a_quest_with_rm_keeps_its_sessions_while_it_waits() {
    let fixture = fixture(&[("Plan: ", status("questions")), ("", approved())], ASKS).await;

    let ran = quest(
        &fixture.context(),
        QuestRequest {
            remove: RemoveOnExit::Remove,
            ..request("asks")
        },
    )
    .await;

    assert_eq!(ran.outcome.result.outcome, QuestOutcome::InputRequired);
    assert_eq!(fixture.sessions(), 1, "the step's session stays");
    let id = ran.outcome.result.quest_id.expect("an ID");
    let sessions = Sessions::open(fixture.context().dirs()).expect("open the sessions");
    assert!(
        sessions.read_quest(&id).expect("read the record").is_some(),
        "the quest's record stays"
    );
    assert!(ran.outcome.hold.is_some(), "the quest keeps its lock");
}

#[tokio::test]
async fn a_send_back_whose_output_asks_the_user_stops() {
    let fixture = fixture(
        &[
            (SENT_BACK, status("questions")),
            ("Plan: ", status("draft")),
            ("Review: ", refused()),
        ],
        ASKS,
    )
    .await;

    let ran = quest(&fixture.context(), request("asks")).await;

    assert_eq!(
        ran.outcome.result.outcome,
        QuestOutcome::InputRequired,
        "{:?}",
        ran.events
    );
    assert_eq!(
        runs(&ran),
        [
            ("plan".to_owned(), 1),
            ("review".to_owned(), 1),
            ("plan".to_owned(), 2)
        ],
        "the check runs once"
    );
    assert_eq!(asked(&ran), ["plan"]);
}

#[tokio::test]
async fn a_wait_names_the_step_a_quest_waits_for() {
    let fixture = fixture(&[("Plan: ", status("questions")), ("", approved())], ASKS).await;
    let ran = quest(&fixture.context(), request("asks")).await;
    let id = ran.outcome.result.quest_id.expect("an ID");
    drop(ran);

    let waited = quest_wait(
        &fixture.context(),
        QuestWaitRequest {
            quest: id.to_string(),
            timeout: None,
            history: false,
        },
    )
    .await
    .expect("ended");

    assert_eq!(waited.document.outcome, Some(QuestOutcome::InputRequired));
    let waiting = waited.waiting.expect("the quest waits");
    assert_eq!(waiting.step, "plan");
    assert_eq!(
        waiting.resume.args().last().map(String::as_str),
        Some("TEXT")
    );
}
