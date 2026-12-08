//! A message sent to a Codex run during its turn: taken by `turn/steer`, refused as too late for
//! a turn that then fails, or unanswered when the turn fails first.

use pandra_ops::ControlError;
use pandra_test_support::{PROMPT_ACK, Scenario, Steer};

use super::{answer, fixture, request};
use crate::common::runs::RunFixture;
use crate::common::runs::{acknowledged, send_message};

/// Runs `steer`'s scenario, sending a message once Codex took the prompt, and returns how the
/// message ended.
async fn run_with_message(f: &RunFixture) -> (pandra_ops::RunOutcome, Result<(), ControlError>) {
    let sent = Box::pin(async {
        acknowledged(f.harness(), PROMPT_ACK).await;
        send_message(&f.context(&[]), "Use v2.").await
    });
    tokio::join!(Box::pin(f.run(request())), sent)
}

/// The `turn/steer` lines Codex read.
fn steers(f: &RunFixture) -> usize {
    f.conversations()[0]
        .stdin
        .iter()
        .filter(|line| line.contains("\"turn/steer\""))
        .count()
}

#[tokio::test]
async fn a_message_steers_the_running_turn() {
    let f = fixture("", &[], &Scenario::codex_message(Steer::Taken)).await;
    let (outcome, sent) = run_with_message(&f).await;
    assert!(sent.is_ok(), "{sent:?}");
    f.assert_ok(&outcome);
    assert_eq!(answer(&f).as_deref(), Some("Steered."));
    assert_eq!(steers(&f), 1);
}

#[tokio::test]
async fn a_steer_refused_before_a_failed_turn_ends_is_a_refusal_not_unread() {
    let f = fixture(
        "",
        &[],
        &Scenario::codex_message(Steer::TooLateForAFailedTurn),
    )
    .await;
    let (outcome, sent) = run_with_message(&f).await;
    assert!(
        matches!(&sent, Err(ControlError::HarnessRefused(reason)) if reason == "the turn ended as failed before Codex took the message"),
        "the refusal reaches its sender before the failed turn ends the run: {sent:?}"
    );
    assert_ne!(outcome.exit_code(), 0, "the turn failed");
    let unread = f.recorded().iter().any(|event| {
        matches!(event, pandra_protocol::Event::Warning(issue) if issue.code == pandra_protocol::IssueCode::MessagesNotRead)
    });
    assert!(
        !unread,
        "a refused message is not counted: {:?}",
        f.warnings()
    );
}

#[tokio::test]
async fn a_steer_unanswered_when_the_turn_fails_is_unconfirmed() {
    let f = fixture("", &[], &Scenario::codex_message(Steer::Unanswered)).await;
    let (outcome, sent) = run_with_message(&f).await;
    assert!(
        matches!(sent, Err(ControlError::Unconfirmed)),
        "Codex may hold it: {sent:?}"
    );
    assert_ne!(outcome.exit_code(), 0, "the turn failed");
}

#[tokio::test]
async fn a_message_taken_but_not_recorded_when_the_turn_fails_is_unread() {
    let f = fixture("", &[], &Scenario::codex_message(Steer::TakenThenFailed)).await;
    let (outcome, sent) = run_with_message(&f).await;
    assert!(sent.is_ok(), "Codex took it: {sent:?}");
    assert_ne!(outcome.exit_code(), 0, "the turn failed");
    let unread: Vec<_> = f
        .recorded()
        .iter()
        .filter_map(|event| match event {
            pandra_protocol::Event::Warning(issue)
                if issue.code == pandra_protocol::IssueCode::MessagesNotRead =>
            {
                issue.details.clone()
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        unread,
        [serde_json::json!({"count": 1})],
        "the taken message was not read"
    );
}

/// The `turn/start` requests Codex read.
fn turn_starts(f: &RunFixture) -> usize {
    f.conversations()[0]
        .stdin
        .iter()
        .filter(|line| line.contains("\"turn/start\""))
        .count()
}

#[tokio::test]
async fn a_codex_parent_takes_a_turn_for_its_child_s_outcome() {
    let f = fixture("", &[], &Scenario::codex_turn_for_a_message("Read.")).await;
    let child = async {
        let [mut child] = crate::nested_detach::waiting_parent(&f, 1)
            .await
            .try_into()
            .ok()
            .expect("one child");
        child.completed("done").await;
    };

    let (outcome, ()) = tokio::join!(f.run(request()), child);

    f.assert_ok(&outcome);
    assert_eq!(answer(&f).as_deref(), Some("Read."));
    assert_eq!(turn_starts(&f), 2, "the outcome's own turn");
}

#[tokio::test]
async fn a_codex_hook_that_drops_an_outcome_ends_the_parent_and_closes_its_links() {
    let f = fixture("", &[], &Scenario::codex_message(Steer::Dropped)).await;
    let children = async {
        let [mut dropped, mut other] = crate::nested_detach::children_of(&f, 2)
            .await
            .try_into()
            .ok()
            .expect("two children");
        // Steered into the prompt's turn, which completes without recording it.
        dropped.completed("done").await;
        other.ended().await;
    };

    let (outcome, ()) = tokio::join!(f.run(request()), children);

    f.assert_ok(&outcome);
    assert_eq!(answer(&f).as_deref(), Some("Steered."), "the turn it had");
}
