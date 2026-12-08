//! `quest resume --prompt` of a quest that waits for the user: the refusals that change nothing,
//! a second answer to one question, and a resume that stops before or after the answer's turn.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pandra_fs::CancelToken;
use pandra_ops::session::ResumePrompt;
use pandra_ops::{
    Context, OperationLimits, QuestRequest, QuestResumeRequest, RemoveOnExit, WorkspaceChoice,
    quest_resume_in,
};
use pandra_protocol::{
    ErrorCode, Event, IssueCode, QuestEvent, QuestId, QuestNotice, QuestOutcome, RecordedQuestEvent,
};
use pandra_state::Sessions;
use pandra_test_support::{Reply, Scenario, TempDir};
use serde_json::json;

use super::record::quest_dir;
use super::resume::{PauseAt, Picks, members, refused};
use super::{CancelOn, Ran, SENT_BACK, issues, quest, quest_fixture_playing, request};
use crate::common::Recorder;
use crate::common::guild::GuildFixture;

/// A schema with the `status` that `ask-user` reads.
const STATUS: &str = r#"{"type":"object","properties":{"status":{"type":"string"}}}"#;

/// The quests of [`fixture`]: `asks`, whose `plan` asks the user when its status is `questions`,
/// checked by `review` and sent back at most once, then `note`; `unchecked`, the same without
/// the check; and `endless`, whose `plan` may be sent back as often as a number can count.
const QUESTS: &[(&str, &str)] = &[
    (
        "asks",
        r#"[[steps]]
name = "plan"
member = "writer"
output-schema = "schemas/status.json"
max-retries = 1
prompt = "Plan: ${{ quest.prompt }}"
ask-user = [{ when = { output.status = "questions" } }]

[[steps.checks]]
name = "review"
member = "writer"
prompt = "Review: ${{ steps.previous.output }}"

[[steps]]
name = "note"
member = "writer"
prompt = "Note: ${{ quest.prompt }}"
"#,
    ),
    (
        "unchecked",
        r#"[[steps]]
name = "plan"
member = "writer"
output-schema = "schemas/status.json"
prompt = "Plan: ${{ quest.prompt }}"
ask-user = [{ when = { output.status = "questions" } }]

[[steps]]
name = "note"
member = "writer"
prompt = "Note: ${{ quest.prompt }}"
"#,
    ),
    (
        "endless",
        r#"[[steps]]
name = "plan"
member = "writer"
output-schema = "schemas/status.json"
max-retries = 4294967295
prompt = "Plan: ${{ quest.prompt }}"
ask-user = [{ when = { output.status = "questions" } }]

[[steps.checks]]
name = "review"
member = "writer"
prompt = "Review: ${{ steps.previous.output }}"
"#,
    ),
];

pub(super) fn status(status: &str) -> Reply {
    Reply::Structured(json!({ "status": status }))
}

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

/// A locked guild with [`QUESTS`], each with the schema `status.json`, and the fake Claude Code
/// playing `replies`.
pub(super) async fn fixture(replies: &[(&str, Reply)]) -> GuildFixture {
    let fixture = quest_fixture_playing(&Scenario::choosing(replies)).await;
    for (name, _) in QUESTS {
        fixture.write_schema(name, "status.json", STATUS);
    }
    fixture.write_guild(&fixture.write_quests(QUESTS));
    fixture.lock().await;
    fixture
}

/// The quest `name`'s run with the request `prompt`.
pub(super) fn asking(name: &str, prompt: &str) -> QuestRequest {
    QuestRequest {
        prompt: Some(ResumePrompt::Text(prompt.to_owned())),
        ..request(name)
    }
}

/// The quest `request` names run to its end; its ID, once nothing holds its lock.
pub(super) async fn ran(
    fixture: &GuildFixture,
    request: QuestRequest,
    ended: QuestOutcome,
) -> QuestId {
    let ran = quest(&fixture.context(), request).await;
    assert_eq!(ran.outcome.result.outcome, ended, "{:?}", ran.events);
    ran.outcome.result.quest_id.expect("an ID")
}

/// The resume of the quest `id` with `prompt` as its text, or none, with `cx`, recording its
/// events.
pub(super) async fn answered(cx: &Context, id: QuestId, prompt: Option<&str>) -> Ran {
    let events = Arc::new(Recorder::default());
    let sockets = TempDir::new();
    let outcome = quest_resume_in(
        &cx.clone().with_events(Arc::<Recorder>::clone(&events)),
        answer_request(id, prompt),
        sockets.path(),
    )
    .await;
    Ran {
        outcome,
        events: events.events(),
    }
}

fn answer_request(id: QuestId, prompt: Option<&str>) -> QuestResumeRequest {
    QuestResumeRequest {
        quest: id.to_string(),
        prompt: prompt.map(|text| ResumePrompt::Text(text.to_owned())),
    }
}

/// The quest `id`'s request, as its file keeps it.
pub(super) fn request_of(fixture: &GuildFixture, id: QuestId) -> String {
    fs::read_to_string(quest_dir(fixture, id).join("request.txt")).expect("the request")
}

/// The bytes of the quest `id`'s record, output, and request.
fn files(fixture: &GuildFixture, id: QuestId) -> Vec<Vec<u8>> {
    ["quest.json", "events.jsonl", "request.txt"]
        .iter()
        .map(|file| fs::read(quest_dir(fixture, id).join(file)).expect("the quest's file"))
        .collect()
}

/// Appends `event` to the quest `id`'s output, as its owner keeps it.
pub(super) fn append(fixture: &GuildFixture, id: QuestId, event: QuestEvent) {
    let line = serde_json::to_string(&RecordedQuestEvent {
        event,
        recorded_at: "2026-11-21T06:10:03Z".parse().expect("a time"),
    })
    .expect("JSON");
    let mut events = OpenOptions::new()
        .append(true)
        .open(quest_dir(fixture, id).join("events.jsonl"))
        .expect("the quest's output");
    writeln!(events, "{line}").expect("append");
}

/// The `quest` event of the attempt `attempt` of the quest `id` named `name`.
pub(super) fn quest_event(id: QuestId, name: &str, attempt: u32) -> QuestEvent {
    QuestEvent::Quest {
        name: name.to_owned(),
        id,
        attempt,
        workspace: "/work".to_owned(),
    }
}

/// The replies of the quest runs below: `plan` asks on the request `wait`, and is done on `done`.
fn two_ends() -> Vec<(&'static str, Reply)> {
    vec![
        ("Plan: wait", status("questions")),
        ("Plan: done", status("done")),
        ("Review: ", approves()),
        ("Note: ", text("Noted.")),
        ("ANSWER", status("done")),
    ]
}

/// A resume refused for its message: the quest run with the request `run_with` ends `ended`,
/// and its resume with `prompt` and `limits` is refused with `code` and `issues`, its first
/// issue naming `step`, and its message or an issue's saying `says`.
struct Refusal<'a> {
    row: &'a str,
    run_with: &'a str,
    ended: QuestOutcome,
    prompt: Option<&'a str>,
    limits: OperationLimits,
    code: ErrorCode,
    issues: Vec<IssueCode>,
    step: Option<&'a str>,
    says: &'a str,
}

#[tokio::test]
async fn a_resume_refused_for_its_message_changes_nothing() {
    // `wait`, an empty line, and the text: one byte past the bound.
    let long = "A".repeat(59);
    let rows = [
        Refusal {
            row: "a waiting quest without --prompt",
            run_with: "wait",
            ended: QuestOutcome::InputRequired,
            prompt: None,
            limits: OperationLimits::default(),
            code: ErrorCode::PreflightFailed,
            issues: vec![IssueCode::PromptMissing],
            step: Some("plan"),
            says: "pass the answer with --prompt TEXT",
        },
        Refusal {
            row: "a waiting quest with an empty --prompt",
            run_with: "wait",
            ended: QuestOutcome::InputRequired,
            prompt: Some(""),
            limits: OperationLimits::default(),
            code: ErrorCode::PreflightFailed,
            issues: vec![IssueCode::PromptMissing],
            step: None,
            says: "the text is empty",
        },
        Refusal {
            row: "a completed quest without --prompt",
            run_with: "done",
            ended: QuestOutcome::Completed,
            prompt: None,
            limits: OperationLimits::default(),
            code: ErrorCode::QuestCompleted,
            issues: Vec::new(),
            step: None,
            says: "--prompt carries a completed one out again",
        },
        Refusal {
            row: "a text that takes the request past its bound",
            run_with: "wait",
            ended: QuestOutcome::InputRequired,
            prompt: Some(&long),
            limits: OperationLimits {
                message_bytes: 64,
                ..OperationLimits::default()
            },
            code: ErrorCode::PreflightFailed,
            issues: vec![IssueCode::PromptInputInvalid],
            step: None,
            says: "would be larger than",
        },
    ];
    let mut fixture = fixture(&two_ends()).await;
    for refusal in rows {
        let row = refusal.row;
        fixture = fixture.with_limits(OperationLimits::default());
        let id = ran(&fixture, asking("asks", refusal.run_with), refusal.ended).await;
        fixture = fixture.with_limits(refusal.limits);
        let before = files(&fixture, id);

        let ran = answered(&fixture.context(), id, refusal.prompt).await;

        assert_eq!(refused(&ran, id), refusal.code, "{row}");
        let error = ran.error().expect("the refusal");
        let found: Vec<IssueCode> = issues(error).into_iter().map(|(code, _)| code).collect();
        assert_eq!(found, refusal.issues, "{row}: {error:?}");
        let step = error
            .issues
            .first()
            .and_then(|issue| issue.details.as_ref()?.get("step")?.as_str());
        assert_eq!(step, refusal.step, "{row}: {error:?}");
        let texts: Vec<&str> = std::iter::once(error.message.as_str())
            .chain(error.issues.iter().map(|issue| issue.message.as_str()))
            .collect();
        assert!(
            texts.iter().any(|text| text.contains(refusal.says)),
            "{row}: {texts:?}"
        );
        assert_eq!(files(&fixture, id), before, "{row}");
    }
}

#[tokio::test]
async fn a_text_that_takes_the_request_to_its_bound_answers_the_quest() {
    // `wait`, an empty line, and the text: the 64 bytes allowed, one fewer than the refused row
    // above.
    let answer = "A".repeat(58);
    let fixture = fixture(&[
        ("Plan: wait", status("questions")),
        (&answer, status("questions")),
    ])
    .await;
    let id = ran(
        &fixture,
        asking("asks", "wait"),
        QuestOutcome::InputRequired,
    )
    .await;
    let fixture = fixture.with_limits(OperationLimits {
        message_bytes: 64,
        ..OperationLimits::default()
    });

    let ran = answered(&fixture.context(), id, Some(&answer)).await;

    assert_eq!(
        ran.outcome.result.outcome,
        QuestOutcome::InputRequired,
        "{:?}",
        ran.events
    );
    assert_eq!(request_of(&fixture, id), format!("wait\n\n{answer}"));
}

#[tokio::test]
async fn a_completed_quest_without_a_message_is_refused_before_the_request_is_read() {
    let fixture = fixture(&two_ends()).await;
    let id = ran(&fixture, asking("asks", "done"), QuestOutcome::Completed).await;
    fs::remove_file(quest_dir(&fixture, id).join("request.txt")).expect("remove the request");

    let ran = answered(&fixture.context(), id, None).await;

    assert_eq!(refused(&ran, id), ErrorCode::QuestCompleted);
}

#[tokio::test]
async fn a_take_over_that_stopped_still_takes_the_answer() {
    let fixture = fixture(&two_ends()).await;
    let id = ran(
        &fixture,
        asking("asks", "wait"),
        QuestOutcome::InputRequired,
    )
    .await;
    // A resume that died after its take-over wrote its `quest` event.
    append(&fixture, id, quest_event(id, "asks", 1));

    let unanswered = answered(&fixture.context(), id, None).await;
    let ran = answered(&fixture.context(), id, Some("ANSWER")).await;

    assert_eq!(refused(&unanswered, id), ErrorCode::PreflightFailed);
    assert_eq!(
        issues(unanswered.error().expect("refused")),
        [(IssueCode::PromptMissing, None)]
    );
    assert_eq!(
        ran.outcome.result.outcome,
        QuestOutcome::Completed,
        "{:?}",
        ran.events
    );
}

/// What another resume does while one with an answer is past its preflight.
#[derive(Clone, Copy, Debug)]
enum Meanwhile {
    /// It answers the quest, whose step asks again.
    AnsweredAndAskedAgain,
    /// Its take-over adds its answer to the request, and it stops before the answer's turn.
    StoppedBeforeTheTurn,
}

#[tokio::test]
async fn a_second_answer_to_one_question_is_refused() {
    let mut replies = vec![("ANSWER-ONE", status("questions"))];
    replies.extend(two_ends());
    let fixture = fixture(&replies).await;
    // Past the preflight, or at its start, before it reads the request.
    let started: Picks = |event| matches!(event, Event::Quest(QuestNotice::Started { .. }));
    let rows: [(&str, Meanwhile, Picks); 3] = [
        ("answered", Meanwhile::AnsweredAndAskedAgain, members),
        ("stopped", Meanwhile::StoppedBeforeTheTurn, members),
        (
            "stopped before the request read",
            Meanwhile::StoppedBeforeTheTurn,
            started,
        ),
    ];
    for (row, meanwhile, when) in rows {
        let id = ran(
            &fixture,
            asking("asks", "wait"),
            QuestOutcome::InputRequired,
        )
        .await;
        let (paused_sender, paused) = sync_channel(1);
        let (go, go_receiver) = sync_channel(1);
        let sink = Arc::new(PauseAt {
            when,
            paused: paused_sender,
            go: Mutex::new(go_receiver),
            events: Mutex::default(),
        });
        let cx = fixture.context().with_events(Arc::<PauseAt>::clone(&sink));
        // On a thread of its own, so the test can act while the sink holds it.
        let first = std::thread::spawn(move || {
            let sockets = TempDir::new();
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a runtime")
                .block_on(quest_resume_in(
                    &cx,
                    answer_request(id, Some("ANSWER-TWO")),
                    sockets.path(),
                ))
        });
        paused
            .recv_timeout(Duration::from_secs(30))
            .expect("the first resume paused");
        match meanwhile {
            Meanwhile::AnsweredAndAskedAgain => {
                let other = answered(&fixture.context(), id, Some("ANSWER-ONE")).await;
                assert_eq!(
                    other.outcome.result.outcome,
                    QuestOutcome::InputRequired,
                    "{:?}",
                    other.events
                );
            }
            Meanwhile::StoppedBeforeTheTurn => {
                let other = interrupted_at_its_quest_event(&fixture, id, "ANSWER-ONE").await;
                assert_eq!(other.outcome.result.outcome, QuestOutcome::Interrupted);
            }
        }
        go.send(()).expect("the first resume waits");
        let first = Ran {
            outcome: first.join().expect("the first resume"),
            events: sink.events.lock().expect("not poisoned").clone(),
        };

        assert_eq!(refused(&first, id), ErrorCode::QuestBusy, "{row}");
        assert_eq!(request_of(&fixture, id), "wait\n\nANSWER-ONE", "{row}");
    }
}

/// The resume of the quest `id` with the answer `text`, interrupted at its `quest` event, after
/// its take-over and before the answer's turn.
async fn interrupted_at_its_quest_event(fixture: &GuildFixture, id: QuestId, text: &str) -> Ran {
    let sink = Arc::new(CancelOn {
        token: CancelToken::new(),
        when: |event| matches!(event, Event::Quest(QuestNotice::Identified(_))),
        events: Mutex::default(),
    });
    let cx = fixture
        .context()
        .with_cancel(sink.token.clone())
        .with_events(Arc::<CancelOn>::clone(&sink));
    let sockets = TempDir::new();
    let outcome = quest_resume_in(&cx, answer_request(id, Some(text)), sockets.path()).await;
    let events = sink.events.lock().expect("not poisoned").clone();
    Ran { outcome, events }
}

#[tokio::test]
async fn an_answer_interrupted_before_its_turn_leaves_the_quest_waiting() {
    let fixture = fixture(&two_ends()).await;
    let request = QuestRequest {
        remove: RemoveOnExit::Remove,
        ..asking("asks", "wait")
    };
    let id = ran(&fixture, request, QuestOutcome::InputRequired).await;

    let stopped = interrupted_at_its_quest_event(&fixture, id, "ANSWER").await;

    assert_eq!(
        stopped.outcome.result.outcome,
        QuestOutcome::Interrupted,
        "{:?}",
        stopped.events
    );
    let waiting = stopped.outcome.waiting.as_ref().expect("still waiting");
    assert_eq!(waiting.step, "plan");
    assert_eq!(stopped.outcome.work, None);
    assert_eq!(fixture.sessions(), 1, "the step's session stays");
    let sessions = Sessions::open(fixture.context().dirs()).expect("open the sessions");
    assert!(sessions.read_quest(&id).expect("readable").is_some());
    drop(stopped);
    let again = answered(&fixture.context(), id, Some("ANSWER")).await;
    assert_eq!(
        again.outcome.result.outcome,
        QuestOutcome::Completed,
        "{:?}",
        again.events
    );
}

#[tokio::test]
async fn an_answer_that_fails_after_its_turn_started_is_not_waiting() {
    let mut replies = vec![(
        "ANSWER",
        Reply::Fail {
            subtype: "error_during_execution".to_owned(),
            text: "Broken.".to_owned(),
            exit: 3,
        },
    )];
    replies.extend(two_ends());
    let fixture = fixture(&replies).await;
    let request = QuestRequest {
        remove: RemoveOnExit::Remove,
        workspace: WorkspaceChoice::Directory(PathBuf::from(".")),
        ..asking("asks", "wait")
    };
    let id = ran(&fixture, request, QuestOutcome::InputRequired).await;

    let ran = answered(&fixture.context(), id, Some("ANSWER")).await;

    assert_eq!(
        ran.outcome.result.outcome,
        QuestOutcome::Failed,
        "{:?}",
        ran.events
    );
    assert_eq!(ran.outcome.waiting, None);
    assert_eq!(fixture.sessions(), 0, "--rm removed every session");
    assert_eq!(
        ran.outcome.work, None,
        "an external workspace with no session"
    );
}

/// Rewrites the turn of each `step` event of the step or check `name` in the quest `id`'s output
/// to `turn`, as an agent could.
fn renumber(fixture: &GuildFixture, id: QuestId, name: &str, turn: u32) {
    let path = quest_dir(fixture, id).join("events.jsonl");
    let text = fs::read_to_string(&path).expect("the output");
    let mut lines = Vec::new();
    for line in text.lines() {
        let mut kept: serde_json::Value = serde_json::from_str(line).expect("JSON");
        if kept["type"] == "step" && kept["step"] == name {
            kept["turn"] = json!(turn);
        }
        lines.push(kept.to_string());
    }
    let mut text = lines.join("\n");
    text.push('\n');
    fs::write(&path, text).expect("rewrite the output");
}

/// The turn of each `step` event in the quest `id`'s output.
fn turns_kept(fixture: &GuildFixture, id: QuestId) -> Vec<u32> {
    Sessions::open(fixture.context().dirs())
        .expect("open the sessions")
        .quest_events(&id)
        .expect("the output")
        .into_iter()
        .filter_map(|kept| match kept.event {
            QuestEvent::Step { turn, .. } => Some(turn),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_turn_that_would_take_the_last_number_fails_the_quest() {
    let fixture = fixture(&[
        ("Plan: ask", status("questions")),
        ("Plan: draft", status("draft")),
        (SENT_BACK, status("questions")),
        ("Review: ", refuses()),
        ("ANSWER", status("draft")),
    ])
    .await;
    // The answer takes `u32::MAX - 1`, and the send-back after the check refuses it would take
    // the last number.
    let send_back = ran(
        &fixture,
        asking("endless", "ask"),
        QuestOutcome::InputRequired,
    )
    .await;
    renumber(&fixture, send_back, "plan", u32::MAX - 2);
    // The check's turn before the wait took `u32::MAX - 1`, and its next would take the last.
    let check = ran(
        &fixture,
        asking("endless", "draft"),
        QuestOutcome::InputRequired,
    )
    .await;
    renumber(&fixture, check, "review", u32::MAX - 1);
    // The turn that asked took `u32::MAX - 1`, so the answer's own would take the last.
    let answer = ran(
        &fixture,
        asking("endless", "ask"),
        QuestOutcome::InputRequired,
    )
    .await;
    renumber(&fixture, answer, "plan", u32::MAX - 1);
    for (row, id, answer_ran, still_waits) in [
        ("a send-back", send_back, true, false),
        ("a check", check, true, false),
        ("the answer", answer, false, true),
    ] {
        let ran = answered(&fixture.context(), id, Some("ANSWER")).await;

        let error = ran.error().expect("the quest fails");
        assert_eq!(error.code, ErrorCode::RecordInvalid, "{row}: {error:?}");
        assert_eq!(
            ran.events.iter().any(
                |event| matches!(event, Event::Quest(QuestNotice::RunStarted { step, .. }) if step == "plan")
            ),
            answer_ran,
            "{row}: the answer's turn runs"
        );
        assert_eq!(ran.outcome.waiting.is_some(), still_waits, "{row}");
        assert!(
            !turns_kept(&fixture, id).contains(&u32::MAX),
            "{row}: {:?}",
            turns_kept(&fixture, id)
        );
    }
}
