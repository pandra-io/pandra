//! A resume with a message: the text goes alone to a member's turn that continues in its session
//! and before the findings of the send-back the resume makes free, and a member's step whose
//! output failed the quest continues its session with it, while a turn that starts from its
//! prompt takes its prompt.

use pandra_ops::OperationLimits;
use pandra_ops::QuestRequest;
use pandra_ops::session::{RemoveSessionsRequest, ResumePrompt, session_rm};
use pandra_protocol::{ErrorCode, Event, IssueCode, QuestOutcome, SessionId};
use pandra_state::Force;
use pandra_test_support::{Reply, Scenario};
use serde_json::json;

use super::answered::point_at;
use super::answers::{answered, request_of};
use super::resume::{identified, interrupted_when};
use super::resume_steps::{
    SENT_BACK, approves, ended, fixture, id_of, interrupted_once_given, messages, refuses, release,
    sent_back, sessions_in, text, turns_of,
};
use super::{Ran, issues, quest, request};
use crate::common::guild::GuildFixture;

/// The whole first line of the message that sends a step back.
const SENT_BACK_LINE: &str = "These checks asked for changes. Fix each finding, or say why you will not fix it, then report what you changed.";

/// The output of [`refuses`], as a check's block of a send-back holds it.
const REFUSAL: &str =
    r#"{"approved":false,"findings":[{"message":"Rename it.","priority":1}],"notes":""}"#;

#[tokio::test]
async fn a_continued_turn_takes_the_message_alone() {
    // Each row: its quest, the message it is interrupted at, the replies, and the step or check
    // whose turn continues.
    let rows = [
        (
            "step",
            "cut",
            "IMPLEMENT",
            vec![
                ("GO ON", Reply::Structured(json!({ "ok": true }))),
                ("IMPLEMENT", Reply::UntilInterrupt),
            ],
            "implement",
        ),
        (
            "check",
            "reviewed",
            "Review: first",
            vec![
                ("GO ON", approves()),
                ("Review: ", Reply::UntilInterrupt),
                ("IMPLEMENT", text("first")),
            ],
            "review",
        ),
    ];
    for (row, name, at, replies, continued) in rows {
        let fixture = fixture(&Scenario::choosing(&replies)).await;
        let first = interrupted_once_given(&fixture, request(name), at).await;
        let (id, _) = identified(&first);
        let before = messages(&fixture).len();

        let ran = answered(&fixture.context(), id, Some("GO ON")).await;

        assert_eq!(ran.outcome.exit_code(), 0, "{row}: {:?}", ran.events);
        assert_eq!(
            messages(&fixture).get(before).map(String::as_str),
            Some("GO ON"),
            "{row}"
        );
        assert_eq!(
            sessions_in(&ran.events, continued),
            sessions_in(&first, continued),
            "{row}: the same session"
        );
    }
}

#[tokio::test]
async fn the_resume_s_send_back_carries_the_message_before_the_findings() {
    let fixture = fixture(&Scenario::choosing(&[
        ("Review: ", refuses()),
        (SENT_BACK, text("again")),
        ("IMPLEMENT", text("first")),
    ]))
    .await;
    let request = QuestRequest {
        prompt: Some(ResumePrompt::Text("hi".to_owned())),
        ..request("twice")
    };
    let mut failed = quest(&fixture.context(), request).await;
    assert_eq!(
        ended(&failed),
        (QuestOutcome::Failed, Some(ErrorCode::QuestChecksFailed)),
        "{:?}",
        failed.events
    );
    release(&mut failed.outcome);
    let id = id_of(&failed);
    let before = messages(&fixture).len();

    let ran = answered(&fixture.context(), id, Some("RULING")).await;

    assert_eq!(
        ended(&ran),
        (QuestOutcome::Failed, Some(ErrorCode::QuestChecksFailed)),
        "{:?}",
        ran.events
    );
    let findings = format!("{SENT_BACK_LINE}\n\n## review\n{REFUSAL}");
    assert_eq!(
        messages(&fixture)[before..],
        [
            format!("RULING\n\n{findings}"),
            "Review: again".to_owned(),
            findings,
            "Review: again".to_owned(),
        ]
    );
    assert_eq!(sent_back(&ran.events), [0, 1]);
    assert_eq!(request_of(&fixture, id), "hi\n\nRULING");
}

#[tokio::test]
async fn a_turn_that_starts_from_its_prompt_takes_its_prompt() {
    let fixture = fixture(&Scenario::choosing(&[("SECOND", text("done"))])).await;
    let first = interrupted_when(&fixture, request("second"), |event| {
        matches!(event, Event::Step { step, event } if step == "first" && matches!(**event, Event::Result(_)))
    })
    .await;
    let (id, _) = identified(&first);

    let ran = answered(&fixture.context(), id, Some("GO ON")).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    assert_eq!(messages(&fixture), ["SECOND"]);
}

#[tokio::test]
async fn a_message_that_takes_the_send_back_past_its_bound_fails_the_quest() {
    // The send-back alone takes 203 bytes: with a text of 51 bytes and its empty line, it takes
    // the 256 allowed, and with one of 52, one byte more. The request, the text, fits either way.
    let rows = [
        (
            "at the bound",
            51,
            (QuestOutcome::Failed, Some(ErrorCode::QuestChecksFailed)),
            vec![],
            None,
            2,
        ),
        (
            "one byte past",
            52,
            (QuestOutcome::Failed, Some(ErrorCode::PreflightFailed)),
            vec![(IssueCode::PromptInputInvalid, None)],
            Some("implement"),
            0,
        ),
    ];
    for (row, length, outcome, found, step, taken) in rows {
        let fixture = fixture(&Scenario::choosing(&[
            ("Review: ", refuses()),
            (SENT_BACK, text("again")),
            ("IMPLEMENT", text("first")),
        ]))
        .await;
        let mut failed = quest(&fixture.context(), request("strict")).await;
        assert_eq!(
            ended(&failed),
            (QuestOutcome::Failed, Some(ErrorCode::QuestChecksFailed)),
            "{row}: {:?}",
            failed.events
        );
        release(&mut failed.outcome);
        let before = messages(&fixture).len();
        let fixture = fixture.with_limits(OperationLimits {
            message_bytes: 256,
            ..OperationLimits::default()
        });

        let ran = answered(
            &fixture.context(),
            id_of(&failed),
            Some(&"R".repeat(length)),
        )
        .await;

        assert_eq!(ended(&ran), outcome, "{row}: {:?}", ran.events);
        let error = ran.error().expect("the failure");
        assert_eq!(issues(error), found, "{row}: {error:?}");
        assert_eq!(
            error
                .issues
                .first()
                .and_then(|issue| issue.details.as_ref()?["step"].as_str()),
            step,
            "{row}"
        );
        assert_eq!(
            messages(&fixture).len() - before,
            taken,
            "{row}: the turns that ran"
        );
    }
}

fn status(status: &str) -> Reply {
    Reply::Structured(json!({ "status": status }))
}

/// The replies of the quest `blocked`: `implement` is blocked on its prompt, and done on `GO ON`.
fn blocked_replies() -> Scenario {
    Scenario::choosing(&[
        ("GO ON", status("done")),
        ("IMPLEMENT", status("blocked")),
        ("Review: ", approves()),
        ("Style: ", approves()),
    ])
}

/// The quest `name` carried out once, which failed with `code`; its run, once nothing holds its
/// lock.
async fn failed_with(fixture: &GuildFixture, name: &str, code: ErrorCode) -> Ran {
    let mut failed = quest(&fixture.context(), request(name)).await;
    assert_eq!(
        ended(&failed),
        (QuestOutcome::Failed, Some(code)),
        "{name}: {:?}",
        failed.events
    );
    release(&mut failed.outcome);
    failed
}

/// The one session of the step or check `name` in `events`.
fn one_session(events: &[Event], name: &str) -> SessionId {
    let [session] = sessions_in(events, name)[..] else {
        panic!("one session of {name}: {events:?}");
    };
    session
}

/// Removes the session `session`.
async fn remove_session(fixture: &GuildFixture, session: SessionId) {
    session_rm(
        &fixture.yes(),
        RemoveSessionsRequest {
            sessions: vec![session.to_string()],
            force: Force::No,
        },
    )
    .await
    .expect("the session is removed");
}

#[tokio::test]
async fn a_step_that_failed_the_quest_continues_its_session_with_the_message() {
    let rows = [
        (
            "to = \"fail\"",
            "blocked",
            "implement",
            blocked_replies(),
            ErrorCode::QuestFailedByStep,
        ),
        (
            "a field next names",
            "picked",
            "pick",
            Scenario::choosing(&[
                ("GO ON", Reply::Structured(json!({ "next": "end" }))),
                ("PICK", Reply::Structured(json!({ "other": 1 }))),
            ]),
            ErrorCode::QuestFieldMissing,
        ),
        (
            "a field ask-user names",
            "unasked",
            "implement",
            Scenario::choosing(&[
                ("GO ON", status("done")),
                ("IMPLEMENT", Reply::Structured(json!({}))),
            ]),
            ErrorCode::QuestFieldMissing,
        ),
    ];
    for (row, name, step, scenario, code) in rows {
        let fixture = fixture(&scenario).await;
        let failed = failed_with(&fixture, name, code).await;
        let before = messages(&fixture).len();

        let ran = answered(&fixture.context(), id_of(&failed), Some("GO ON")).await;

        assert_eq!(
            ended(&ran),
            (QuestOutcome::Completed, None),
            "{row}: {:?}",
            ran.events
        );
        assert_eq!(
            messages(&fixture).get(before).map(String::as_str),
            Some("GO ON"),
            "{row}"
        );
        assert_eq!(
            sessions_in(&ran.events, step),
            [one_session(&failed.events, step)],
            "{row}: the step's session of the failed run"
        );
        assert_eq!(turns_of(&ran.events, step), [1], "{row}");
        assert_eq!(sent_back(&ran.events), Vec::<u32>::new(), "{row}");
    }
}

#[tokio::test]
async fn a_told_step_s_checks_continue_their_sessions_and_all_run() {
    let fixture = fixture(&blocked_replies()).await;
    let failed = failed_with(&fixture, "blocked", ErrorCode::QuestFailedByStep).await;
    let before = messages(&fixture).len();

    let ran = answered(&fixture.context(), id_of(&failed), Some("GO ON")).await;

    assert_eq!(
        ended(&ran),
        (QuestOutcome::Completed, None),
        "{:?}",
        ran.events
    );
    let mut sent = messages(&fixture)[before..].to_vec();
    sent.sort();
    assert_eq!(
        sent,
        [
            "GO ON",
            r#"Review: {"status":"done"}"#,
            r#"Style: {"status":"done"}"#,
        ]
    );
    for check in ["review", "style"] {
        assert_eq!(turns_of(&ran.events, check), [1], "{check}");
        assert_eq!(
            sessions_in(&ran.events, check),
            [one_session(&failed.events, check)],
            "{check} continues its session"
        );
    }
}

#[tokio::test]
async fn a_told_step_may_be_sent_back_max_retries_times() {
    // `blocked` may be sent back once: `review` asks for changes to the told turn's answer.
    let fixture = fixture(&Scenario::choosing(&[
        ("GO ON", status("done")),
        (SENT_BACK, status("fixed")),
        ("IMPLEMENT", status("blocked")),
        (r#"Review: {"status":"done"}"#, refuses()),
        ("Review: ", approves()),
        ("Style: ", approves()),
    ]))
    .await;
    let failed = failed_with(&fixture, "blocked", ErrorCode::QuestFailedByStep).await;

    let ran = answered(&fixture.context(), id_of(&failed), Some("GO ON")).await;

    assert_eq!(
        ended(&ran),
        (QuestOutcome::Completed, None),
        "{:?}",
        ran.events
    );
    assert_eq!(turns_of(&ran.events, "implement"), [1, 2]);
    assert_eq!(sent_back(&ran.events), [1], "the send-back counts");
}

/// How a told step's session is made one that is not its own.
#[derive(Clone, Copy, Debug)]
enum NotOwn {
    Removed,
    AnotherStep,
}

#[tokio::test]
async fn a_told_step_whose_session_is_not_its_own_starts_over_with_its_prompt() {
    for row in [NotOwn::Removed, NotOwn::AnotherStep] {
        let fixture = fixture(&blocked_replies()).await;
        let failed = failed_with(&fixture, "blocked", ErrorCode::QuestFailedByStep).await;
        let id = id_of(&failed);
        let step = one_session(&failed.events, "implement");
        let review = one_session(&failed.events, "review");
        match row {
            NotOwn::Removed => remove_session(&fixture, step).await,
            NotOwn::AnotherStep => point_at(&fixture, id, "implement", review),
        }
        fixture.play(&Scenario::choosing(&[
            ("IMPLEMENT", status("done")),
            ("Review: ", approves()),
            ("Style: ", approves()),
        ]));
        let before = messages(&fixture).len();

        let ran = answered(&fixture.context(), id, Some("GO ON")).await;

        assert_eq!(
            ended(&ran),
            (QuestOutcome::Completed, None),
            "{row:?}: {:?}",
            ran.events
        );
        let sent = messages(&fixture)[before..].to_vec();
        assert_eq!(
            sent.first().map(String::as_str),
            Some("IMPLEMENT"),
            "{row:?}"
        );
        assert!(
            !sent.iter().any(|message| message == "GO ON"),
            "{row:?}: {sent:?}"
        );
        let new_step = one_session(&ran.events, "implement");
        let new_review = one_session(&ran.events, "review");
        assert!(
            ![step, review].contains(&new_step) && ![step, review].contains(&new_review),
            "{row:?}: new sessions"
        );
    }
}

#[tokio::test]
async fn a_told_step_whose_check_session_was_removed_keeps_its_own() {
    let fixture = fixture(&blocked_replies()).await;
    let failed = failed_with(&fixture, "blocked", ErrorCode::QuestFailedByStep).await;
    let review = one_session(&failed.events, "review");
    remove_session(&fixture, review).await;
    let before = messages(&fixture).len();

    let ran = answered(&fixture.context(), id_of(&failed), Some("GO ON")).await;

    assert_eq!(
        ended(&ran),
        (QuestOutcome::Completed, None),
        "{:?}",
        ran.events
    );
    assert_eq!(
        messages(&fixture).get(before).map(String::as_str),
        Some("GO ON")
    );
    assert_eq!(
        sessions_in(&ran.events, "implement"),
        [one_session(&failed.events, "implement")],
        "the step keeps its session"
    );
    assert_ne!(
        one_session(&ran.events, "review"),
        review,
        "the check starts in a new session"
    );
}
