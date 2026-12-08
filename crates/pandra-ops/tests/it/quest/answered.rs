//! What `quest resume --prompt` carries out: an answer continues the step's session in the same
//! attempt without counting toward `max-retries`, and a completed quest given a message is carried
//! out again from its first step, each step and check continuing its earlier session.

use std::fs;

use pandra_ops::session::{RemoveSessionsRequest, session_rm};
use pandra_ops::{QuestRequest, WorkspaceChoice};
use pandra_protocol::{
    ErrorCode, Event, QuestEvent, QuestId, QuestNotice, QuestOutcome, RecordedQuestEvent,
    SessionId, Tagged,
};
use pandra_state::Force;
use pandra_test_support::{Reply, Scenario};
use serde_json::json;

use super::answers::{answered, approves, asking, fixture, ran, refuses, request_of, status, text};
use super::commands::with_bash;
use super::record::quest_dir;
use super::resume::{attempts, identified};
use super::{Ran, SENT_BACK, quest, quest_fixture_playing, request};
use crate::common::guild::GuildFixture;

/// Each message the fake Claude Code was given, oldest first, and whether the start that took it
/// created its session rather than resumed one.
fn given(fixture: &GuildFixture) -> Vec<(String, bool)> {
    let prompts = fixture.prompts();
    let created = fixture
        .claude()
        .invocations()
        .into_iter()
        .filter(|invocation| !invocation.stdin.is_empty())
        .map(|invocation| invocation.argv.iter().any(|arg| arg == "--session-id"));
    prompts.into_iter().zip(created).collect()
}

/// Each session the step or check `name` had in `events`, once each, in the order they came.
fn sessions_in(events: &[Event], name: &str) -> Vec<SessionId> {
    let mut sessions = Vec::new();
    for event in events {
        if let Event::Step { step, event } = event
            && step == name
            && let Event::Session { started, .. } = &**event
            && !sessions.contains(&started.session_id)
        {
            sessions.push(started.session_id);
        }
    }
    sessions
}

/// The turns of the step or check `name` that started in `events`.
fn turns_of(events: &[Event], name: &str) -> Vec<u32> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::Quest(QuestNotice::RunStarted { step, turn, .. }) if step == name => Some(*turn),
            _ => None,
        })
        .collect()
}

use super::resume_steps::ended;

#[tokio::test]
async fn an_answer_continues_the_step_in_its_session() {
    let fixture = fixture(&[
        ("Plan: wait", status("questions")),
        ("ANSWER", status("done")),
        ("Review: ", approves()),
        ("Note: ", text("Noted.")),
    ])
    .await;
    let first = quest(&fixture.context(), asking("asks", "wait")).await;
    let (id, _) = identified(&first.events);
    drop(first.outcome.hold);
    let before = fixture.prompts().len();

    let ran = answered(&fixture.context(), id, Some("ANSWER")).await;

    assert_eq!(
        ended(&ran),
        (QuestOutcome::Completed, None),
        "{:?}",
        ran.events
    );
    assert_eq!(
        given(&fixture)[before],
        ("ANSWER".to_owned(), false),
        "the text alone, in the step's session"
    );
    assert_eq!(
        sessions_in(&ran.events, "plan"),
        sessions_in(&first.events, "plan")
    );
    assert_eq!(attempts(&fixture, id), [1, 1]);
    assert_eq!(turns_of(&ran.events, "plan"), [2]);
}

#[tokio::test]
async fn an_answer_does_not_count_and_earlier_send_backs_do() {
    let draft = |name: &str| format!("Review: {}", json!({ "status": name }));
    let rows = [
        (
            "an answer, then a send-back",
            vec![
                ("Plan: wait".to_owned(), status("questions")),
                ("ANSWER".to_owned(), status("one")),
                (draft("one"), refuses()),
                (SENT_BACK.to_owned(), status("two")),
                (draft("two"), approves()),
                ("Note: ".to_owned(), text("Noted.")),
            ],
            (QuestOutcome::Completed, None),
        ),
        (
            "a send-back that asks, then an answer",
            vec![
                ("Plan: wait".to_owned(), status("one")),
                (draft("one"), refuses()),
                (SENT_BACK.to_owned(), status("questions")),
                ("ANSWER".to_owned(), status("three")),
                (draft("three"), refuses()),
            ],
            (QuestOutcome::Failed, Some(ErrorCode::QuestChecksFailed)),
        ),
    ];
    for (row, replies, expected) in rows {
        let replies: Vec<(&str, Reply)> = replies
            .iter()
            .map(|(contains, reply)| (contains.as_str(), reply.clone()))
            .collect();
        let fixture = fixture(&replies).await;
        let id = ran(
            &fixture,
            asking("asks", "wait"),
            QuestOutcome::InputRequired,
        )
        .await;

        let ran = answered(&fixture.context(), id, Some("ANSWER")).await;

        assert_eq!(ended(&ran), expected, "{row}: {:?}", ran.events);
    }
}

#[tokio::test]
async fn a_second_answer_follows_the_first() {
    let fixture = fixture(&[
        ("Plan: wait", status("questions")),
        ("ANSWER-ONE", status("questions")),
        ("ANSWER-TWO", status("done")),
        ("Review: ", approves()),
        ("Note: ", text("Noted.")),
    ])
    .await;
    let first = quest(&fixture.context(), asking("asks", "wait")).await;
    let (id, _) = identified(&first.events);
    drop(first.outcome.hold);

    let one = answered(&fixture.context(), id, Some("ANSWER-ONE")).await;
    drop(one.outcome.hold);
    // Kept as given, its line break included, as `quest run` keeps its request.
    let two = answered(&fixture.context(), id, Some("ANSWER-TWO\n")).await;

    assert_eq!(one.outcome.result.outcome, QuestOutcome::InputRequired);
    assert_eq!(
        ended(&two),
        (QuestOutcome::Completed, None),
        "{:?}",
        two.events
    );
    let turns = [
        turns_of(&first.events, "plan"),
        turns_of(&one.events, "plan"),
        turns_of(&two.events, "plan"),
    ]
    .concat();
    assert_eq!(turns, [1, 2, 3]);
    assert_eq!(attempts(&fixture, id), [1, 1, 1]);
    assert_eq!(
        request_of(&fixture, id),
        "wait\n\nANSWER-ONE\n\nANSWER-TWO\n"
    );
}

#[tokio::test]
async fn a_waiting_step_whose_session_was_removed_starts_over() {
    let draft = format!("Review: {}", json!({ "status": "draft" }));
    let fixture = fixture(&[
        ("Plan: wait\n\nANSWER", status("again")),
        ("Plan: wait", status("draft")),
        (&draft, refuses()),
        (SENT_BACK, status("questions")),
        ("Review: ", refuses()),
    ])
    .await;
    let first = quest(&fixture.context(), asking("asks", "wait")).await;
    assert_eq!(first.outcome.result.outcome, QuestOutcome::InputRequired);
    let (id, _) = identified(&first.events);
    drop(first.outcome.hold);
    let [step] = sessions_in(&first.events, "plan")[..] else {
        panic!("one session of the step: {:?}", first.events);
    };
    session_rm(
        &fixture.yes(),
        RemoveSessionsRequest {
            sessions: vec![step.to_string()],
            force: Force::No,
        },
    )
    .await
    .expect("the step's session is removed");
    let before = fixture.prompts().len();

    let ran = answered(&fixture.context(), id, Some("ANSWER")).await;

    assert_eq!(
        given(&fixture)[before],
        ("Plan: wait\n\nANSWER".to_owned(), true),
        "the step's prompt, in a new session"
    );
    assert_eq!(turns_of(&ran.events, "plan"), [3]);
    let [old_check] = sessions_in(&first.events, "review")[..] else {
        panic!("one session of the check: {:?}", first.events);
    };
    assert!(
        !sessions_in(&ran.events, "review").contains(&old_check),
        "the check starts over with its step: {:?}",
        ran.events
    );
    // The send-back before the wait still counts against `max-retries = 1`.
    assert_eq!(
        ended(&ran),
        (QuestOutcome::Failed, Some(ErrorCode::QuestChecksFailed)),
        "{:?}",
        ran.events
    );
}

#[tokio::test]
async fn a_later_step_reads_the_answer_in_the_request() {
    let fixture = fixture(&[
        ("Note: ", text("Noted.")),
        ("Plan: ", status("questions")),
        ("ANSWER", status("done")),
    ])
    .await;
    let without = QuestRequest {
        prompt: None,
        ..request("unchecked")
    };
    for (row, request, expected) in [
        (
            "after a request",
            asking("unchecked", "hi"),
            "Note: hi\n\nANSWER",
        ),
        ("after no request", without, "Note: ANSWER"),
    ] {
        let id = ran(&fixture, request, QuestOutcome::InputRequired).await;

        let ran = answered(&fixture.context(), id, Some("ANSWER")).await;

        assert_eq!(ended(&ran), (QuestOutcome::Completed, None), "{row}");
        assert_eq!(
            fixture.prompts().last().map(String::as_str),
            Some(expected),
            "{row}"
        );
    }
}

/// A quest `again`: `first`, a command; `plan`, checked by `review`, whose `next` skips `skipped`
/// on the route `skip`; and `last`.
const AGAIN: &str = r#"[[steps]]
name = "first"
run = "echo once >> first.log; echo first-out"

[[steps]]
name = "plan"
member = "writer"
output-schema = "schemas/route.json"
prompt = "Plan: ${{ quest.prompt }}"
next = [{ when = { output.route = "skip" }, to = "last" }]

[[steps.checks]]
name = "review"
member = "writer"
prompt = "Review: ${{ quest.prompt }}"

[[steps]]
name = "skipped"
member = "writer"
prompt = "Skipped: ${{ quest.prompt }}"

[[steps]]
name = "last"
member = "writer"
prompt = "Last: ${{ quest.prompt }}"
"#;

/// A fixture with the quest [`AGAIN`], and its run with the request `hi`, which completed.
async fn again_completed() -> (GuildFixture, Ran) {
    let fixture = quest_fixture_playing(&Scenario::choosing(&[
        (
            "Plan: hi\n\nAGAIN",
            Reply::Structured(json!({ "route": "on" })),
        ),
        ("Plan: hi", Reply::Structured(json!({ "route": "skip" }))),
        ("Review: ", approves()),
        ("Skipped: ", text("Skipped.")),
        ("Last: ", text("Last.")),
    ]))
    .await;
    with_bash(&fixture);
    fixture.write_schema("again", "route.json", super::steps::ROUTE);
    fixture.write_guild(&fixture.write_quest("again", AGAIN));
    fixture.lock().await;
    let request = QuestRequest {
        workspace: WorkspaceChoice::Generated,
        ..asking("again", "hi")
    };
    let mut first = quest(&fixture.context(), request).await;
    assert_eq!(
        first.outcome.result.outcome,
        QuestOutcome::Completed,
        "{:?}",
        first.events
    );
    drop(first.outcome.hold.take());
    (fixture, first)
}

#[tokio::test]
async fn a_completed_quest_with_a_message_runs_again_from_its_first_step() {
    let (fixture, first) = again_completed().await;
    let (id, workspace) = identified(&first.events);
    let [last] = sessions_in(&first.events, "last")[..] else {
        panic!("one session of last: {:?}", first.events);
    };
    session_rm(
        &fixture.yes(),
        RemoveSessionsRequest {
            sessions: vec![last.to_string()],
            force: Force::No,
        },
    )
    .await
    .expect("last's session is removed");
    let before = fixture.prompts().len();

    let ran = answered(&fixture.context(), id, Some("AGAIN")).await;

    assert_eq!(
        ended(&ran),
        (QuestOutcome::Completed, None),
        "{:?}",
        ran.events
    );
    assert_eq!(attempts(&fixture, id), [1, 2]);
    assert_eq!(
        given(&fixture)[before..],
        [
            ("Plan: hi\n\nAGAIN".to_owned(), false),
            ("Review: hi\n\nAGAIN".to_owned(), false),
            ("Skipped: hi\n\nAGAIN".to_owned(), true),
            ("Last: hi\n\nAGAIN".to_owned(), true),
        ]
    );
    for name in ["plan", "review"] {
        assert_eq!(
            sessions_in(&ran.events, name),
            sessions_in(&first.events, name),
            "{name} continues its session"
        );
    }
    assert_eq!(
        std::fs::read_to_string(workspace.join("first.log")).expect("the command's log"),
        "once\nonce\n",
        "the command runs again"
    );
}

#[tokio::test]
async fn an_interrupted_quest_whose_last_step_finished_runs_again_with_a_message() {
    let (fixture, first) = again_completed().await;
    let (id, workspace) = identified(&first.events);
    // The owner died after the last step finished, before it wrote the quest's `result`.
    let path = quest_dir(&fixture, id).join("events.jsonl");
    let output = fs::read_to_string(&path).expect("the output");
    let kept: Vec<&str> = output.lines().collect();
    let result: RecordedQuestEvent = serde_json::from_str(kept[kept.len() - 1]).expect("an event");
    assert!(matches!(result.event, QuestEvent::Result(_)), "{result:?}");
    fs::write(&path, format!("{}\n", kept[..kept.len() - 1].join("\n"))).expect("rewrite");
    let before = fixture.prompts().len();

    let ran = answered(&fixture.context(), id, Some("AGAIN")).await;

    assert_eq!(
        ended(&ran),
        (QuestOutcome::Completed, None),
        "{:?}",
        ran.events
    );
    assert_eq!(attempts(&fixture, id), [1, 2]);
    assert_eq!(
        fs::read_to_string(workspace.join("first.log")).expect("the command's log"),
        "once\nonce\n",
        "the command runs again"
    );
    assert_eq!(
        fixture.prompts().get(before).map(String::as_str),
        Some("Plan: hi\n\nAGAIN")
    );
}

/// Rewrites each `session` event of the step or check `name` in the quest `id`'s output to name
/// `session`, as an agent could.
pub(super) fn point_at(fixture: &GuildFixture, id: QuestId, name: &str, session: SessionId) {
    let path = quest_dir(fixture, id).join("events.jsonl");
    let text = fs::read_to_string(&path).expect("the output");
    let mut lines = String::new();
    for line in text.lines() {
        let mut kept: RecordedQuestEvent = serde_json::from_str(line).expect("an event");
        if let QuestEvent::Session(Tagged {
            step: Some(step),
            event,
        }) = &mut kept.event
            && step == name
        {
            event.session_id = session;
        }
        lines.push_str(&serde_json::to_string(&kept).expect("JSON"));
        lines.push('\n');
    }
    fs::write(&path, lines).expect("rewrite the output");
}

#[tokio::test]
async fn a_session_made_for_another_step_is_not_resumed() {
    let draft = format!("Review: {}", json!({ "status": "draft" }));
    let fixture = fixture(&[
        ("Plan: wait\n\nANSWER", status("done")),
        ("Plan: wait", status("draft")),
        (&draft, refuses()),
        (SENT_BACK, status("questions")),
        ("Review: ", approves()),
        ("Note: ", text("Noted.")),
    ])
    .await;
    let first = quest(&fixture.context(), asking("asks", "wait")).await;
    assert_eq!(first.outcome.result.outcome, QuestOutcome::InputRequired);
    let (id, _) = identified(&first.events);
    drop(first.outcome.hold);
    let [check] = sessions_in(&first.events, "review")[..] else {
        panic!("one session of the check: {:?}", first.events);
    };
    // The output names the check's session as the step's.
    point_at(&fixture, id, "plan", check);
    let before = fixture.prompts().len();

    let ran = answered(&fixture.context(), id, Some("ANSWER")).await;

    assert_eq!(
        given(&fixture)[before],
        ("Plan: wait\n\nANSWER".to_owned(), true),
        "the step's prompt in a new session, not the answer in the check's"
    );
    assert!(
        !sessions_in(&ran.events, "plan").contains(&check),
        "{:?}",
        ran.events
    );
}

#[tokio::test]
async fn a_session_made_for_another_step_is_not_carried_on_again() {
    let (fixture, first) = again_completed().await;
    let (id, _) = identified(&first.events);
    let [last] = sessions_in(&first.events, "last")[..] else {
        panic!("one session of last: {:?}", first.events);
    };
    // The output names another step's session, which no check made, as the step's.
    point_at(&fixture, id, "plan", last);
    let before = fixture.prompts().len();

    let ran = answered(&fixture.context(), id, Some("AGAIN")).await;

    assert_eq!(
        given(&fixture)[before],
        ("Plan: hi\n\nAGAIN".to_owned(), true),
        "the step's prompt in a new session, not in last's"
    );
    assert!(
        !sessions_in(&ran.events, "plan").contains(&last),
        "{:?}",
        ran.events
    );
}

#[tokio::test]
async fn a_session_of_another_quest_is_not_resumed() {
    let fixture = fixture(&[
        ("Plan: wait\n\nANSWER", status("done")),
        ("Plan: wait", status("questions")),
        ("Review: ", approves()),
        ("Note: ", text("Noted.")),
        ("ANSWER", status("done")),
    ])
    .await;
    let ours = quest(&fixture.context(), asking("asks", "wait")).await;
    let theirs = quest(&fixture.context(), asking("asks", "wait")).await;
    let (id, _) = identified(&ours.events);
    drop(ours.outcome.hold);
    drop(theirs.outcome.hold);
    let [foreign] = sessions_in(&theirs.events, "plan")[..] else {
        panic!("one session of the other quest's step: {:?}", theirs.events);
    };
    // The output names the same step's session of another quest.
    point_at(&fixture, id, "plan", foreign);
    let before = fixture.prompts().len();

    let ran = answered(&fixture.context(), id, Some("ANSWER")).await;

    assert_eq!(
        given(&fixture)[before],
        ("Plan: wait\n\nANSWER".to_owned(), true),
        "the step's prompt in a new session, not the answer in the other quest's"
    );
    assert!(
        !sessions_in(&ran.events, "plan").contains(&foreign),
        "{:?}",
        ran.events
    );
}

#[tokio::test]
async fn an_answer_takes_its_own_session_when_the_listing_fails() {
    let fixture = fixture(&[
        ("Plan: wait", status("questions")),
        ("ANSWER", status("done")),
        ("Review: ", approves()),
        ("Note: ", text("Noted.")),
    ])
    .await;
    let first = quest(&fixture.context(), asking("asks", "wait")).await;
    let (id, _) = identified(&first.events);
    drop(first.outcome.hold);
    // An unrelated session that says it is active, whose lock file cannot be opened, so the
    // listing of every session fails.
    let other = quest(&fixture.context(), asking("unchecked", "wait")).await;
    drop(other.outcome.hold);
    let [broken] = sessions_in(&other.events, "plan")[..] else {
        panic!("one session of the other quest: {:?}", other.events);
    };
    let record = fixture
        .data()
        .join("sessions")
        .join(broken.to_string())
        .join("session.json");
    let mut fields: serde_json::Value =
        serde_json::from_slice(&fs::read(&record).expect("the record")).expect("JSON");
    fields["state"] = "active".into();
    fs::write(&record, fields.to_string()).expect("the record");
    let lock = fixture
        .data()
        .join("locks")
        .join(format!("session-{broken}.lock"));
    fs::remove_file(&lock).ok();
    fs::create_dir(&lock).expect("a directory at the lock's path");
    let before = fixture.prompts().len();

    let ran = answered(&fixture.context(), id, Some("ANSWER")).await;

    assert_eq!(
        ended(&ran),
        (QuestOutcome::Completed, None),
        "{:?}",
        ran.events
    );
    assert_eq!(
        given(&fixture)[before],
        ("ANSWER".to_owned(), false),
        "the answer, in the step's own session"
    );
}
