//! A quest resumed in the middle of a step: a member's turn cut short continues in its session
//! with the fixed message, the verdicts given in the round stand, a round that asked for changes
//! sends the step back at once, and send-backs count within each attempt.

use std::fs;
use std::sync::Arc;
use std::time::Duration;

use pandra_fs::CancelToken;
use tokio::time::{Instant, sleep};

use pandra_ops::session::{RemoveSessionsRequest, session_rm};
use pandra_ops::{QuestEnded, QuestRequest, quest_run_in};
use pandra_protocol::{ErrorCode, Event, QuestId, QuestNotice, QuestOutcome, SessionId};
use pandra_state::Force;
use pandra_test_support::{Reply, Scenario, TempDir};
use serde_json::{Value, json};

use super::resume::{attempts, identified, interrupted_when, resumed, starts};
use crate::common::guild::GuildFixture;

use super::{Ran, SCHEMA, quest, quest_fixture_playing, request};
use crate::common::Recorder;

/// The message that continues a turn cut short.
const CONTINUE: &str =
    "Your last turn ended before it was done. Continue the task from where you stopped.";

/// The first words of the message that sends a step back.
pub(super) const SENT_BACK: &str = "These checks asked for changes.";

pub(super) fn approves() -> Reply {
    Reply::Structured(json!({ "approved": true, "findings": [], "notes": "" }))
}

pub(super) fn refuses() -> Reply {
    Reply::Structured(json!({
        "approved": false,
        "findings": [{ "priority": 1, "message": "Rename it." }],
        "notes": "",
    }))
}

pub(super) fn text(text: &str) -> Reply {
    Reply::Text(text.to_owned())
}

/// The quests below, each a name and its quest file: each step and check is the path member
/// `writer`'s or a script.
const QUESTS: &[(&str, &str)] = &[
    (
        "cut",
        r#"[[steps]]
name = "implement"
member = "writer"
prompt = "IMPLEMENT"
output-schema = "schemas/out.json"
"#,
    ),
    (
        "reviewed",
        r#"[[steps]]
name = "implement"
member = "writer"
prompt = "IMPLEMENT"

[[steps.checks]]
name = "review"
member = "writer"
prompt = "Review: ${{ steps.previous.output }}"
"#,
    ),
    (
        "round",
        r#"[[steps]]
name = "implement"
member = "writer"
prompt = "IMPLEMENT"

[[steps.checks]]
name = "fast"
run = "true"

[[steps.checks]]
name = "slow"
member = "writer"
needs = ["fast"]
prompt = "Slow: ${{ steps.previous.output }}"
"#,
    ),
    (
        "strict",
        r#"[[steps]]
name = "implement"
member = "writer"
prompt = "IMPLEMENT"
max-retries = 0

[[steps.checks]]
name = "review"
member = "writer"
prompt = "Review: ${{ steps.previous.output }}"
"#,
    ),
    (
        "twice",
        r#"[[steps]]
name = "implement"
member = "writer"
prompt = "IMPLEMENT"
max-retries = 1

[[steps.checks]]
name = "review"
member = "writer"
prompt = "Review: ${{ steps.previous.output }}"
"#,
    ),
    (
        "second",
        r#"[[steps]]
name = "first"
run = "echo one"

[[steps]]
name = "second"
member = "writer"
prompt = "SECOND"
"#,
    ),
    (
        "blocked",
        r#"[[steps]]
name = "implement"
member = "writer"
prompt = "IMPLEMENT"
output-schema = "schemas/status.json"
max-retries = 1
next = [{ when = { output.status = "blocked" }, to = "fail" }]

[[steps.checks]]
name = "review"
member = "writer"
prompt = "Review: ${{ steps.previous.output }}"

[[steps.checks]]
name = "style"
member = "writer"
prompt = "Style: ${{ steps.previous.output }}"
"#,
    ),
    (
        "unasked",
        r#"[[steps]]
name = "implement"
member = "writer"
prompt = "IMPLEMENT"
output-schema = "schemas/status.json"
ask-user = [{ when = { output.status = "questions" } }]
"#,
    ),
    (
        "counted",
        r#"[[steps]]
name = "implement"
member = "writer"
prompt = "IMPLEMENT"
max-retries = 1

[[steps.checks]]
name = "fast"
run = "true"

[[steps.checks]]
name = "count"
run = "n=0; [ -e count ] && read -r n < count; n=$((n + 1)); echo $n > count; [ $n -ge 5 ]"
"#,
    ),
    (
        "gated",
        r#"[[steps]]
name = "decide"
run = "[ -e go ] && echo go || echo fail"
next = [{ when = { output = "fail" }, to = "fail" }]

[[steps]]
name = "after"
run = "echo after"
"#,
    ),
    (
        "picked",
        r#"[[steps]]
name = "pick"
member = "writer"
prompt = "PICK"
output-schema = "schemas/pick.json"
next = [{ when = { output.next = "end" }, to = "end" }]
"#,
    ),
];

/// The schema of the steps of `blocked` and `unasked`.
const STATUS: &str = r#"{"type":"object","properties":{"status":{"type":"string"}}}"#;

/// The schema of `picked`'s step.
const PICK: &str =
    r#"{"type":"object","properties":{"next":{"type":"string"},"other":{"type":"integer"}}}"#;

/// A fixture with the quests above, `bash` on the quest's `PATH`, and the fake Claude Code
/// playing `scenario`.
pub(super) async fn fixture(scenario: &Scenario) -> GuildFixture {
    let fixture = quest_fixture_playing(scenario).await;
    super::commands::with_bash(&fixture);
    fixture.write_schema("cut", "out.json", SCHEMA);
    fixture.write_schema("picked", "pick.json", PICK);
    fixture.write_schema("blocked", "status.json", STATUS);
    fixture.write_schema("unasked", "status.json", STATUS);
    fixture.write_guild(&fixture.write_quests(QUESTS));
    fixture.lock().await;
    fixture
}

/// Carries out the quest `request` names until the fake Claude Code has taken the message
/// `message`, so the turn's session holds a conversation, then interrupts it; returns its events.
pub(super) async fn interrupted_once_given(
    fixture: &GuildFixture,
    request: QuestRequest,
    message: &str,
) -> Vec<Event> {
    let token = CancelToken::new();
    let events = Arc::new(Recorder::default());
    let cx = fixture
        .context()
        .with_cancel(token.clone())
        .with_events(Arc::<Recorder>::clone(&events));
    let sockets = TempDir::new();
    let given = async {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !messages(fixture).iter().any(|given| given == message) {
            assert!(Instant::now() < deadline, "no message {message:?}");
            sleep(Duration::from_millis(20)).await;
        }
        token.cancel();
    };
    let (outcome, ()) = tokio::join!(quest_run_in(&cx, request, sockets.path()), given);
    let events = events.events();
    assert_eq!(
        outcome.result.outcome,
        QuestOutcome::Interrupted,
        "{events:?}"
    );
    events
}

/// The session of `event` when it is the session event of the step or check `name`.
fn session_in(event: &Event, name: &str) -> Option<SessionId> {
    match event {
        Event::Step { step, event } if step == name => match &**event {
            Event::Session { started, .. } => Some(started.session_id),
            _ => None,
        },
        _ => None,
    }
}

/// Each session the step or check `name` had in `events`.
pub(super) fn sessions_in(events: &[Event], name: &str) -> Vec<SessionId> {
    events
        .iter()
        .filter_map(|event| session_in(event, name))
        .collect()
}

/// The turns of the step or check `name` that started in `events`.
pub(super) fn turns_of(events: &[Event], name: &str) -> Vec<u32> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::Quest(QuestNotice::RunStarted { step, turn, .. }) if step == name => Some(*turn),
            _ => None,
        })
        .collect()
}

/// The count of each `sent back` line in `events`.
pub(super) fn sent_back(events: &[Event]) -> Vec<u32> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::Quest(QuestNotice::SentBack { count, .. }) => Some(*count),
            _ => None,
        })
        .collect()
}

/// Each message the fake Claude Code was given, with the schema its `initialize` request held,
/// oldest first.
fn given(fixture: &GuildFixture) -> Vec<(String, Option<Value>)> {
    fixture
        .claude()
        .invocations()
        .iter()
        .filter_map(|invocation| {
            let lines: Vec<Value> = invocation
                .stdin
                .iter()
                .filter_map(|line| serde_json::from_str(line).ok())
                .collect();
            let message = lines
                .iter()
                .find(|line| line["type"] == "user")?
                .pointer("/message/content")?
                .as_str()?
                .to_owned();
            let schema = lines
                .iter()
                .find(|line| line["request"]["subtype"] == "initialize")
                .and_then(|line| line["request"].get("jsonSchema").cloned());
            Some((message, schema))
        })
        .collect()
}

/// The messages the fake Claude Code was given, oldest first.
pub(super) fn messages(fixture: &GuildFixture) -> Vec<String> {
    given(fixture)
        .into_iter()
        .map(|(message, _)| message)
        .collect()
}

/// The ID of the quest of `ran`'s events.
pub(super) fn id_of(ran: &Ran) -> QuestId {
    identified(&ran.events).0
}

/// How `outcome` ended, with the code of the quest's own error.
pub(super) fn ended(ran: &Ran) -> (QuestOutcome, Option<ErrorCode>) {
    (
        ran.outcome.result.outcome,
        ran.error().map(|error| error.code),
    )
}

/// Lets a later command take the quest `outcome` holds.
pub(super) fn release(outcome: &mut QuestEnded) {
    drop(outcome.hold.take());
}

#[tokio::test]
async fn a_cut_short_member_turn_continues_in_its_session() {
    let fixture = fixture(&Scenario::choosing(&[
        ("Your last turn", Reply::Structured(json!({ "ok": true }))),
        ("IMPLEMENT", Reply::UntilInterrupt),
    ]))
    .await;
    let first = interrupted_once_given(&fixture, request("cut"), "IMPLEMENT").await;
    let (id, _) = identified(&first);

    let ran = resumed(&fixture.context(), id).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    let schema: Value = serde_json::from_str(SCHEMA).expect("JSON");
    assert_eq!(
        given(&fixture),
        [
            ("IMPLEMENT".to_owned(), Some(schema.clone())),
            (CONTINUE.to_owned(), Some(schema)),
        ]
    );
    assert_eq!(
        sessions_in(&ran.events, "implement"),
        sessions_in(&first, "implement"),
        "the same session"
    );
}

#[tokio::test]
async fn a_removed_session_starts_the_step_over() {
    let fixture = fixture(&Scenario::choosing(&[
        ("Review: first", refuses()),
        (SENT_BACK, Reply::UntilInterrupt),
        ("IMPLEMENT", text("first")),
    ]))
    .await;
    let first = interrupted_when(&fixture, request("reviewed"), |event| {
        starts(event, "implement", 2)
    })
    .await;
    let (id, _) = identified(&first);
    let [step] = sessions_in(&first, "implement")[..] else {
        panic!("one session of the step: {first:?}");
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
    fixture.play(&Scenario::choosing(&[
        ("Review: first", approves()),
        ("IMPLEMENT", text("first")),
    ]));
    let before = messages(&fixture).len();

    let ran = resumed(&fixture.context(), id).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    assert_eq!(messages(&fixture)[before..], ["IMPLEMENT", "Review: first"]);
    let [new_step] = sessions_in(&ran.events, "implement")[..] else {
        panic!("one session of the step: {:?}", ran.events);
    };
    assert_ne!(new_step, step, "the step starts in a new session");
    let [old_check] = sessions_in(&first, "review")[..] else {
        panic!("one session of the check: {first:?}");
    };
    assert!(
        !sessions_in(&ran.events, "review").contains(&old_check),
        "the check starts over with its step"
    );
}

#[tokio::test]
async fn verdicts_given_in_the_round_stand() {
    let fixture = fixture(&Scenario::choosing(&[
        ("Slow: ", Reply::UntilInterrupt),
        ("Your last turn", approves()),
        ("IMPLEMENT", text("first")),
    ]))
    .await;
    let first = interrupted_once_given(&fixture, request("round"), "Slow: first").await;
    let (id, _) = identified(&first);

    let ran = resumed(&fixture.context(), id).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    assert_eq!(
        turns_of(&ran.events, "fast"),
        Vec::<u32>::new(),
        "fast approved"
    );
    assert_eq!(turns_of(&ran.events, "slow"), [1]);
    assert_eq!(
        messages(&fixture).last().map(String::as_str),
        Some(CONTINUE)
    );
    assert_eq!(
        sessions_in(&ran.events, "slow"),
        sessions_in(&first, "slow"),
        "slow continues in its session"
    );
}

#[tokio::test]
async fn a_quest_whose_checks_failed_is_sent_back_at_once() {
    let fixture = fixture(&Scenario::choosing(&[
        ("Review: first", refuses()),
        ("Review: second", approves()),
        (SENT_BACK, text("second")),
        ("IMPLEMENT", text("first")),
    ]))
    .await;
    let mut failed = quest(&fixture.context(), request("strict")).await;
    assert_eq!(
        ended(&failed),
        (QuestOutcome::Failed, Some(ErrorCode::QuestChecksFailed)),
        "{:?}",
        failed.events
    );
    release(&mut failed.outcome);
    let before = messages(&fixture).len();

    let ran = resumed(&fixture.context(), id_of(&failed)).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    let sent: Vec<String> = messages(&fixture)[before..].to_vec();
    assert!(
        sent.len() == 2 && sent[0].starts_with(SENT_BACK) && sent[1] == "Review: second",
        "{sent:?}"
    );
    assert_eq!(turns_of(&ran.events, "implement"), [1]);
    assert_eq!(sent_back(&ran.events), [0], "the send-back does not count");
    assert_eq!(
        sessions_in(&ran.events, "implement"),
        sessions_in(&failed.events, "implement"),
        "in the step's session"
    );
}

#[tokio::test]
async fn a_continued_step_s_checks_judge_its_new_answer() {
    let fixture = fixture(&Scenario::choosing(&[
        ("Review: first", refuses()),
        ("Review: second", approves()),
        (SENT_BACK, Reply::UntilInterrupt),
        ("Your last turn", text("second")),
        ("IMPLEMENT", text("first")),
    ]))
    .await;
    let first = interrupted_when(&fixture, request("reviewed"), |event| {
        starts(event, "implement", 2)
    })
    .await;
    let (id, _) = identified(&first);

    let ran = resumed(&fixture.context(), id).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    assert_eq!(
        messages(&fixture).last().map(String::as_str),
        Some("Review: second")
    );
    assert_eq!(sent_back(&ran.events), Vec::<u32>::new());
}

/// `counted` carried out three times: failed, resumed and failed again, and resumed to its end.
async fn counted(fixture: &GuildFixture) -> [Ran; 3] {
    let mut first = quest(&fixture.context(), request("counted")).await;
    release(&mut first.outcome);
    let id = id_of(&first);
    let mut second = resumed(&fixture.context(), id).await;
    release(&mut second.outcome);
    let third = resumed(&fixture.context(), id).await;
    [first, second, third]
}

#[tokio::test]
async fn send_backs_count_per_attempt() {
    let fixture = fixture(&Scenario::choosing(&[
        (SENT_BACK, text("again")),
        ("IMPLEMENT", text("first")),
    ]))
    .await;

    let attempts_ran = counted(&fixture).await;

    let summary: Vec<_> = attempts_ran
        .iter()
        .map(|ran| {
            (
                ended(ran).0,
                turns_of(&ran.events, "implement"),
                sent_back(&ran.events),
                turns_of(&ran.events, "count").len(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            (QuestOutcome::Failed, vec![1, 2], vec![1], 2),
            (QuestOutcome::Failed, vec![1, 2], vec![0, 1], 2),
            (QuestOutcome::Completed, vec![1], vec![0], 1),
        ]
    );
    assert_eq!(attempts(&fixture, id_of(&attempts_ran[0])), [1, 2, 3]);
}

#[tokio::test]
async fn a_check_that_approved_before_the_resume_is_not_never_started() {
    let fixture = fixture(&Scenario::choosing(&[
        (SENT_BACK, text("again")),
        ("IMPLEMENT", text("first")),
    ]))
    .await;

    let [_, second, _] = counted(&fixture).await;

    let error = second.error().expect("the second attempt failed");
    assert_eq!(error.code, ErrorCode::QuestChecksFailed);
    assert_eq!(
        error
            .details
            .as_ref()
            .map(|details| &details["not_started"]),
        Some(&json!([]))
    );
}

#[tokio::test]
async fn a_step_whose_next_failed_runs_again() {
    // A command step whose output first fails the quest.
    let fixture = fixture(&Scenario::choosing(&[(
        "PICK",
        Reply::Structured(json!({ "other": 1 })),
    )]))
    .await;
    let mut failed = quest(&fixture.context(), request("gated")).await;
    assert_eq!(
        ended(&failed),
        (QuestOutcome::Failed, Some(ErrorCode::QuestFailedByStep))
    );
    release(&mut failed.outcome);
    let (id, workspace) = identified(&failed.events);
    fs::write(workspace.join("go"), "").expect("go");
    let ran = resumed(&fixture.context(), id).await;
    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    assert_eq!(
        turns_of(&ran.events, "decide"),
        [1],
        "the command runs again"
    );

    // A member's step whose answer lacks the field its `next` names.
    let mut failed = quest(&fixture.context(), request("picked")).await;
    assert_eq!(
        ended(&failed),
        (QuestOutcome::Failed, Some(ErrorCode::QuestFieldMissing))
    );
    release(&mut failed.outcome);
    fixture.play(&Scenario::choosing(&[(
        "PICK",
        Reply::Structured(json!({ "next": "end" })),
    )]));
    let ran = resumed(&fixture.context(), id_of(&failed)).await;
    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    let [old] = sessions_in(&failed.events, "pick")[..] else {
        panic!("one session: {:?}", failed.events);
    };
    let [new] = sessions_in(&ran.events, "pick")[..] else {
        panic!("one session: {:?}", ran.events);
    };
    assert_ne!(new, old, "the member's step starts in a new session");
}
