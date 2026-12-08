//! Messages sent to a headless run on Claude Code while it waits for the agent's background
//! work, or while Claude Code is in a turn of its own: a message's turn, a stop, a failure, the
//! usage, and an output schema over every turn.

use std::time::Duration;

use pandra_ops::ContextOptions;
use pandra_protocol::{IssueCode, Outcome};
use pandra_test_support::claude_steps::{
    assistant_text, expect_message, init, lifecycle, named_result,
};
use pandra_test_support::{
    MESSAGE_ACK, PROMPT_ACK, Scenario, Step, background_tasks, follow_up, local_agent,
};
use serde_json::json;

use crate::common::runs::{
    RunFixture, acknowledged, request, send_message, stop_run, structured_request,
};

/// A message sent while the run waits for background work gets its turn, and the run ends only
/// with the turn after the work ended, since a turn ends the run only when no message waits and
/// no background work runs.
#[tokio::test]
async fn a_message_sent_during_the_wait_for_background_work_has_its_turn() {
    let mut steps = vec![
        Step::Emit(background_tasks(&[local_agent("a")])),
        Step::Emit(assistant_text("First.")),
        Step::Emit(named_result("First.", &["${prompt}"])),
        expect_message("message", Some(MESSAGE_ACK)),
        lifecycle("${message}", "started"),
        init(),
        Step::Emit(assistant_text("Second.")),
        Step::Emit(named_result("Second.", &["${message}"])),
        Step::Emit(background_tasks(&[])),
    ];
    steps.extend(follow_up("Third.", json!({})));
    let f = RunFixture::with_scenario(&Scenario::claude_taking(steps)).await;
    // A run that leaves the message waiting ends at this limit instead of after 10 minutes.
    let options = ContextOptions {
        background_wait: Some(Duration::from_secs(20)),
        ..ContextOptions::default()
    };
    let cx = f.context_with(options, &[]);
    let sent = async {
        f.waiting_for_background().await;
        send_message(&cx, "Use v2.").await
    };

    let (outcome, sent) = tokio::join!(f.run_in(&cx, request()), sent);

    assert!(sent.is_ok(), "{sent:?}");
    assert_eq!(outcome.result.outcome, Outcome::Completed, "{}", f.events());
    assert_eq!(
        outcome.answer.and_then(|answer| answer.text).as_deref(),
        Some("Third."),
        "the turn after the work ended"
    );
    let usage = outcome.result.usage;
    assert_eq!(
        (usage.input_tokens, usage.output_tokens),
        (Some(30), Some(15)),
        "every turn's usage once"
    );
}

/// A message sent while Claude Code is in a turn it took by itself during the wait is read in
/// that turn, which stays Claude Code's own: the run goes on to the turn after the work ended.
#[tokio::test]
async fn a_message_read_in_a_turn_of_claude_code_s_own_does_not_hold_the_run() {
    let mut steps = vec![
        Step::Emit(background_tasks(&[local_agent("a")])),
        Step::Emit(assistant_text("First.")),
        Step::Emit(named_result("First.", &["${prompt}"])),
        init(),
        expect_message("message", Some(MESSAGE_ACK)),
        lifecycle("${message}", "queued"),
        lifecycle("${message}", "started"),
    ];
    steps.extend(follow_up("Second.", json!({})).into_iter().skip(1));
    steps.push(Step::Emit(background_tasks(&[])));
    steps.extend(follow_up("Third.", json!({})));
    let f = RunFixture::with_scenario(&Scenario::claude_taking(steps)).await;
    let cx = f.context(&[]);
    let sent = async {
        f.waiting_for_background().await;
        send_message(&cx, "Use v2.").await
    };

    let run = tokio::time::timeout(Duration::from_secs(20), f.run_in(&cx, request()));
    let (outcome, sent) = tokio::join!(run, sent);

    assert!(sent.is_ok(), "{sent:?}");
    let outcome = outcome.expect("the run ends within 20 seconds");
    assert_eq!(outcome.result.outcome, Outcome::Completed, "{}", f.events());
    assert_eq!(
        outcome.answer.and_then(|answer| answer.text).as_deref(),
        Some("Third."),
        "the turn after the work ended"
    );
}

/// A turn Claude Code takes by itself that fails while a message sent during the wait has not
/// been read ends the run as failed, before the message's turn, and the message is unread.
#[tokio::test]
async fn a_failed_turn_of_claude_code_s_own_ends_the_run_before_a_message_s_turn() {
    let mut failed = follow_up(
        "",
        json!({"subtype": "error_during_execution", "is_error": true}),
    );
    failed.remove(1);
    let mut steps = vec![
        Step::Emit(background_tasks(&[local_agent("a")])),
        Step::Emit(assistant_text("First.")),
        Step::Emit(named_result("First.", &["${prompt}"])),
        expect_message("message", Some(MESSAGE_ACK)),
        lifecycle("${message}", "queued"),
        Step::Emit(background_tasks(&[])),
    ];
    steps.extend(failed);
    steps.extend([
        lifecycle("${message}", "started"),
        init(),
        Step::Emit(assistant_text("Second.")),
        Step::Emit(named_result("Second.", &["${message}"])),
    ]);
    let f = RunFixture::with_scenario(&Scenario::claude_taking(steps)).await;
    let cx = f.context(&[]);
    let sent = async {
        f.waiting_for_background().await;
        send_message(&cx, "Use v2.").await
    };

    let (outcome, sent) = tokio::join!(f.run_in(&cx, request()), sent);

    assert!(sent.is_ok(), "{sent:?}");
    assert_eq!(outcome.result.outcome, Outcome::Failed, "{}", f.events());
    assert_eq!(outcome.answer, None);
    let unread: Vec<_> = f
        .warnings()
        .into_iter()
        .filter(|issue| issue.code == IssueCode::MessagesNotRead)
        .map(|issue| issue.details)
        .collect();
    assert_eq!(unread, [Some(json!({"count": 1}))]);
}

/// The usage of a turn Claude Code took by itself while a message waits counts when the harness
/// then exits before the message's turn.
#[tokio::test]
async fn a_turn_of_claude_code_s_own_counts_when_the_harness_exits_before_a_message_s_turn() {
    let mut steps = vec![
        Step::Emit(background_tasks(&[local_agent("a")])),
        Step::Emit(assistant_text("First.")),
        Step::Emit(named_result("First.", &["${prompt}"])),
        expect_message("message", Some(MESSAGE_ACK)),
        lifecycle("${message}", "queued"),
    ];
    steps.extend(follow_up("Noted.", json!({})));
    steps.push(Step::Exit(1));
    let f = RunFixture::with_scenario(&Scenario::claude_taking(steps)).await;
    let cx = f.context(&[]);
    let sent = async {
        f.waiting_for_background().await;
        send_message(&cx, "Use v2.").await
    };

    let (outcome, sent) = tokio::join!(f.run_in(&cx, request()), sent);

    assert!(sent.is_ok(), "{sent:?}");
    assert_eq!(outcome.result.outcome, Outcome::Failed, "{}", f.events());
    let usage = outcome.result.usage;
    assert_eq!(
        (usage.input_tokens, usage.output_tokens),
        (Some(20), Some(10)),
        "the prompt's turn and Claude Code's own"
    );
    assert_eq!(
        unread(&f),
        [
            "1 message(s) the harness took were not read, because the turn ended as failed; resume the session with them"
        ]
    );
}

/// The messages of the `messages_not_read` warnings the run gave.
fn unread(f: &RunFixture) -> Vec<String> {
    f.warnings()
        .into_iter()
        .filter(|issue| issue.code == IssueCode::MessagesNotRead)
        .map(|issue| issue.message)
        .collect()
}

/// A completed turn's result that names `uuid` and gives `structured`.
fn structured_result(text: &str, uuid: &str, structured: serde_json::Value) -> Step {
    let mut result = named_result(text, &[uuid]);
    result["structured_output"] = structured;
    Step::Emit(result)
}

/// The prompt's answer matches the schema, the turn of a message sent during it ends in text
/// while a task runs, and a later turn of Claude Code's own answers again: the run waits, since
/// a turn's answer matched, and answers with the latest that matches.
#[tokio::test]
async fn a_message_s_turn_in_text_does_not_stop_the_wait_under_a_schema() {
    let mut steps = vec![
        expect_message("message", Some(MESSAGE_ACK)),
        lifecycle("${message}", "queued"),
        Step::Emit(background_tasks(&[local_agent("a")])),
        Step::Emit(assistant_text(r#"{"word":"A"}"#)),
        structured_result(r#"{"word":"A"}"#, "${prompt}", json!({"word": "A"})),
        lifecycle("${message}", "started"),
        init(),
        Step::Emit(assistant_text("B, once the task ends.")),
        Step::Emit(named_result("B, once the task ends.", &["${message}"])),
        Step::Emit(background_tasks(&[])),
    ];
    steps.extend(follow_up(
        r#"{"word":"B"}"#,
        json!({"structured_output": {"word": "B"}}),
    ));
    let f = RunFixture::with_scenario(&Scenario::claude_taking(steps)).await;
    let cx = f.context(&[]);
    let sent = async {
        acknowledged(f.harness(), PROMPT_ACK).await;
        send_message(&cx, "Use v2.").await
    };

    let (outcome, sent) = tokio::join!(f.run_in(&cx, structured_request(&f)), sent);

    assert!(sent.is_ok(), "{sent:?}");
    assert_eq!(outcome.result.outcome, Outcome::Completed, "{}", f.events());
    assert_eq!(
        outcome.answer.and_then(|answer| answer.data),
        Some(json!({"word": "B"}))
    );
}

/// A subagent's hand-back gives Claude Code a turn of its own that answers in text after the
/// list emptied, and the turn for the subagent's notification starts right after it with the
/// answer that matches: the run waits for that turn and answers with it.
#[tokio::test]
async fn the_turn_after_a_hand_back_s_turn_answers_the_run_under_a_schema() {
    let mut steps = vec![
        Step::Emit(background_tasks(&[local_agent("a")])),
        Step::Emit(assistant_text("NONE")),
        structured_result(r#"{"word":"NONE"}"#, "${prompt}", json!({"word": "NONE"})),
        Step::Emit(background_tasks(&[])),
    ];
    steps.extend(follow_up(
        "PINEAPPLE",
        json!({"origin": {"kind": "peer", "handback": true}}),
    ));
    steps.extend(follow_up(
        r#"{"word":"PINEAPPLE"}"#,
        json!({"structured_output": {"word": "PINEAPPLE"}}),
    ));
    let f = RunFixture::with_scenario(&Scenario::claude_taking(steps)).await;
    let cx = f.context(&[]);

    let outcome = f.run_in(&cx, structured_request(&f)).await;

    assert_eq!(outcome.result.outcome, Outcome::Completed, "{}", f.events());
    assert_eq!(
        outcome.answer.and_then(|answer| answer.data),
        Some(json!({"word": "PINEAPPLE"}))
    );
}

/// The prompt's answer does not match the schema, a message's turn gives the only answer that
/// does, and the turn Claude Code takes by itself after the work ends in text: the run waits
/// for that turn and answers with the message's.
#[tokio::test]
async fn a_message_s_turn_can_give_the_only_answer_that_matches() {
    let mut steps = vec![
        expect_message("message", Some(MESSAGE_ACK)),
        lifecycle("${message}", "queued"),
        Step::Emit(background_tasks(&[local_agent("a")])),
        Step::Emit(assistant_text("NONE")),
        Step::Emit(named_result("NONE", &["${prompt}"])),
        lifecycle("${message}", "started"),
        init(),
        Step::Emit(assistant_text(r#"{"word":"M"}"#)),
        structured_result(r#"{"word":"M"}"#, "${message}", json!({"word": "M"})),
        Step::Emit(background_tasks(&[])),
    ];
    steps.extend(follow_up("Done.", json!({})));
    let f = RunFixture::with_scenario(&Scenario::claude_taking(steps)).await;
    let cx = f.context(&[]);
    let sent = async {
        acknowledged(f.harness(), PROMPT_ACK).await;
        send_message(&cx, "Use v2.").await
    };

    let (outcome, sent) = tokio::join!(f.run_in(&cx, structured_request(&f)), sent);

    assert!(sent.is_ok(), "{sent:?}");
    assert_eq!(outcome.result.outcome, Outcome::Completed, "{}", f.events());
    assert_eq!(
        outcome.answer.and_then(|answer| answer.data),
        Some(json!({"word": "M"}))
    );
    let usage = outcome.result.usage;
    assert_eq!(
        (usage.input_tokens, usage.output_tokens),
        (Some(30), Some(15)),
        "the turn after the work ran"
    );
}

/// A message read in a turn Claude Code took by itself, whose result lists it and which
/// completes with no work left: the run answers with that turn, the one that read the message,
/// and counts every turn.
#[tokio::test]
async fn a_turn_of_claude_code_s_own_that_read_the_message_answers_the_run() {
    let mut steps = vec![
        Step::Emit(background_tasks(&[local_agent("a")])),
        Step::Emit(assistant_text("First.")),
        Step::Emit(named_result("First.", &["${prompt}"])),
        expect_message("message", Some(MESSAGE_ACK)),
        lifecycle("${message}", "queued"),
        init(),
        Step::Emit(background_tasks(&[])),
    ];
    steps.extend(follow_up("Noted.", lists_the_message()).into_iter().skip(1));
    let f = RunFixture::with_scenario(&Scenario::claude_taking(steps)).await;
    let cx = f.context(&[]);
    let sent = async {
        f.waiting_for_background().await;
        send_message(&cx, "Use v2.").await
    };

    let (outcome, sent) = tokio::join!(f.run_in(&cx, request()), sent);

    assert!(sent.is_ok(), "{sent:?}");
    assert_eq!(outcome.result.outcome, Outcome::Completed, "{}", f.events());
    assert_eq!(
        outcome.answer.and_then(|answer| answer.text).as_deref(),
        Some("Noted.")
    );
    let usage = outcome.result.usage;
    assert_eq!(
        (usage.input_tokens, usage.output_tokens),
        (Some(20), Some(10))
    );
}

/// The fields of a result that lists the message sent during the wait.
fn lists_the_message() -> serde_json::Value {
    json!({"user_message_uuid": "${message}", "user_message_uuids": ["${message}"]})
}

/// The steps after the prompt's turn: a message sent during the wait, and a turn Claude Code
/// took by itself that runs until it gets the interrupt `cause` calls for, then reads the
/// message, completes, and lists it, as a turn racing an interrupt does.
fn own_turn_racing_an_interrupt(cause: Vec<Step>) -> Vec<Step> {
    let mut steps = vec![
        Step::Emit(background_tasks(&[local_agent("a")])),
        Step::Emit(assistant_text("First.")),
        Step::Emit(named_result("First.", &["${prompt}"])),
        expect_message("message", Some(MESSAGE_ACK)),
        lifecycle("${message}", "queued"),
        // The work ends before Claude Code's turn, so nothing is left to wait for after it.
        Step::Emit(background_tasks(&[])),
        init(),
        Step::Emit(assistant_text("Working on it.")),
    ];
    steps.extend(cause);
    steps.extend([
        Step::Expect {
            pattern: json!({"type": "control_request", "request": {"subtype": "interrupt"}}),
            bind: [("interrupt_id".to_owned(), "/request_id".to_owned())].into(),
            ack: None,
        },
        Step::Emit(json!({
            "type": "control_response",
            "response": {"subtype": "success", "request_id": "${interrupt_id}", "response": {}},
        })),
        lifecycle("${message}", "started"),
    ]);
    steps.extend(follow_up("Noted.", lists_the_message()).into_iter().skip(1));
    steps
}

/// `session stop` during a turn of Claude Code's own while a message waits stops the harness at
/// once, with no interrupt for a turn only stopping ends, and the run ends `interrupted`.
#[tokio::test]
async fn a_stop_during_a_turn_of_claude_code_s_own_stops_the_harness_at_once() {
    let steps = own_turn_racing_an_interrupt(Vec::new());
    let f = RunFixture::with_scenario(&Scenario::claude_taking(steps)).await;
    let cx = f.context(&[]);
    let stopped = async {
        f.waiting_for_background().await;
        let sent = send_message(&cx, "Use v2.").await;
        // Claude Code's own turn has started once its text is reported.
        f.reported("Working on it.").await;
        stop_run(&cx).await;
        sent
    };

    let (outcome, _) = tokio::join!(f.run_in(&cx, request()), stopped);

    assert_eq!(
        (outcome.result.outcome, outcome.exit_code(), outcome.answer),
        (Outcome::Interrupted, 130, None),
        "{}",
        f.events()
    );
    let written = written(&f);
    assert!(
        !written
            .iter()
            .any(|line| line.contains(r#""subtype":"interrupt""#)),
        "{written:?}"
    );
}

/// An authentication retry during a turn of Claude Code's own while a message waits: the run
/// fails as an interrupted login does, even when that turn reads the message and completes.
#[tokio::test]
async fn a_rejected_login_during_a_turn_of_claude_code_s_own_fails_the_run() {
    let retry = Step::Emit(json!({
        "type": "system",
        "subtype": "api_retry",
        "error": "authentication_failed",
        "session_id": "${arg:--session-id|--resume}",
    }));
    let steps = own_turn_racing_an_interrupt(vec![retry]);
    let f = RunFixture::with_scenario(&Scenario::claude_taking(steps)).await;
    let cx = f.context(&[]);
    let sent = async {
        f.waiting_for_background().await;
        send_message(&cx, "Use v2.").await
    };

    let (outcome, _) = tokio::join!(f.run_in(&cx, request()), sent);

    assert_eq!(
        (outcome.result.outcome, outcome.answer),
        (Outcome::Failed, None),
        "{}",
        f.events()
    );
}

/// The lines the fake harness read from Pandra, of every process it ran.
fn written(f: &RunFixture) -> Vec<String> {
    f.harness()
        .invocations()
        .into_iter()
        .flat_map(|invocation| invocation.stdin)
        .collect()
}

/// `session stop` while a message sent during the wait waits for its turn: the run stops the
/// harness at once, as in the wait, with no interrupt for a turn that has not started.
#[tokio::test]
async fn a_stop_while_a_sent_message_waits_for_its_turn_stops_at_once() {
    let steps = vec![
        Step::Emit(background_tasks(&[local_agent("a")])),
        Step::Emit(assistant_text("First.")),
        Step::Emit(named_result("First.", &["${prompt}"])),
        expect_message("message", Some(MESSAGE_ACK)),
        lifecycle("${message}", "queued"),
    ];
    let f = RunFixture::with_scenario(&Scenario::claude_taking(steps)).await;
    let cx = f.context(&[]);
    let stopped = async {
        f.waiting_for_background().await;
        // The send returns once the harness took the message.
        let sent = send_message(&cx, "Use v2.").await;
        stop_run(&cx).await;
        sent
    };

    let (outcome, sent) = tokio::join!(f.run_in(&cx, request()), stopped);

    assert!(sent.is_ok(), "{sent:?}");
    assert_eq!(
        (outcome.result.outcome, outcome.exit_code()),
        (Outcome::Interrupted, 130),
        "{}",
        f.events()
    );
    let written = written(&f);
    assert!(
        !written
            .iter()
            .any(|line| line.contains(r#""subtype":"interrupt""#)),
        "{written:?}"
    );
    assert_eq!(
        unread(&f),
        [
            "1 message(s) the harness took were not read, because the turn ended as interrupted; resume the session with them"
        ]
    );
}

/// `session stop` during a turn of Claude Code's own while the interrupt for a rejected login
/// is pending: the stop still stops the harness at once, and the run ends `interrupted`.
#[tokio::test]
async fn a_stop_while_a_rejected_login_interrupts_a_turn_of_claude_code_s_own_stops_at_once() {
    let steps = vec![
        Step::Emit(background_tasks(&[local_agent("a")])),
        Step::Emit(assistant_text("First.")),
        Step::Emit(named_result("First.", &["${prompt}"])),
        expect_message("message", Some(MESSAGE_ACK)),
        lifecycle("${message}", "queued"),
        init(),
        Step::Emit(json!({
            "type": "system",
            "subtype": "api_retry",
            "error": "authentication_failed",
            "session_id": "${arg:--session-id|--resume}",
        })),
        Step::Emit(assistant_text("Retrying.")),
    ];
    let f = RunFixture::with_scenario(&Scenario::claude_taking(steps)).await;
    let cx = f.context(&[]);
    let stopped = async {
        f.waiting_for_background().await;
        let sent = send_message(&cx, "Use v2.").await;
        // The rejected login has been read once the text after it is reported.
        f.reported("Retrying.").await;
        stop_run(&cx).await;
        sent
    };

    let (outcome, sent) = tokio::join!(f.run_in(&cx, request()), stopped);

    assert!(sent.is_ok(), "{sent:?}");
    assert_eq!(
        (outcome.result.outcome, outcome.exit_code()),
        (Outcome::Interrupted, 130),
        "{}",
        f.events()
    );
}
