//! A headless run on Claude Code that waits for the agent's background work and answers with
//! the last turn.

use std::time::{Duration, Instant};

use pandra_ops::ContextOptions;
use pandra_protocol::{ErrorCode, Event, IssueCode, Outcome};
use pandra_test_support::claude_steps::named_result;
use pandra_test_support::{
    Scenario, Step, background_tasks, follow_up, hook_callback, local_agent, local_bash,
};
use serde_json::{Value, json};

use super::session::{PATIENCE, POLL};
use super::{error_event, kinds};
use crate::common::runs::{RunFixture, request, structured_request};

/// A scenario whose prompt's turn answers `NONE` while `tasks` run in the background, then plays
/// `steps`.
fn with_tasks(tasks: &[Value], steps: Vec<Step>) -> Scenario {
    Scenario::background(&[background_tasks(tasks)], "NONE", steps)
}

/// The text of the run's one answer.
fn answer_text(f: &RunFixture) -> Option<String> {
    let [answer] = f.answers().try_into().expect("one answer");
    answer.text
}

#[tokio::test]
async fn the_answer_is_the_last_turn_s() {
    let mut steps = vec![Step::Emit(background_tasks(&[]))];
    steps.extend(follow_up("PINEAPPLE", json!({})));
    let f = RunFixture::with_scenario(&with_tasks(&[local_agent("a")], steps)).await;

    let outcome = f.run(request()).await;

    assert_eq!(answer_text(&f).as_deref(), Some("PINEAPPLE"));
    assert_eq!(outcome.result.outcome, Outcome::Completed);
    assert_eq!(outcome.exit_code(), 0);
}

#[tokio::test]
async fn the_wait_goes_on_after_a_follow_up_that_leaves_a_task() {
    let mut steps = vec![Step::Emit(background_tasks(&[local_agent("b")]))];
    steps.extend(follow_up("ONE", json!({})));
    steps.push(Step::Emit(background_tasks(&[])));
    steps.extend(follow_up("TWO", json!({})));
    let f =
        RunFixture::with_scenario(&with_tasks(&[local_agent("a"), local_agent("b")], steps)).await;

    f.run(request()).await;

    assert_eq!(answer_text(&f).as_deref(), Some("TWO"));
}

#[tokio::test]
async fn a_task_that_ended_during_the_turn_is_answered() {
    let before = [
        background_tasks(&[local_bash("b", None)]),
        background_tasks(&[]),
    ];
    let scenario = Scenario::background(&before, "NONE", follow_up("DONE", json!({})));
    let f = RunFixture::with_scenario(&scenario).await;

    f.run(request()).await;

    assert_eq!(answer_text(&f).as_deref(), Some("DONE"));
}

#[tokio::test]
async fn usage_is_the_sum_of_the_turns() {
    let usage = json!({
        "input_tokens": 20,
        "output_tokens": 7,
        "cache_creation_input_tokens": 0,
        "cache_read_input_tokens": 0,
    });
    let mut steps = vec![Step::Emit(background_tasks(&[]))];
    // The prompt's turn used 10 and 5 tokens; Claude Code's cost is the process's total.
    steps.extend(follow_up(
        "PINEAPPLE",
        json!({"usage": usage, "total_cost_usd": 0.03}),
    ));
    let f = RunFixture::with_scenario(&with_tasks(&[local_agent("a")], steps)).await;

    let outcome = f.run(request()).await;

    let usage = outcome.result.usage;
    assert_eq!(
        (usage.input_tokens, usage.output_tokens),
        (Some(30), Some(12))
    );
    let cost = usage.cost_usd.expect("a cost");
    assert!(
        (cost - 0.03).abs() < 1e-9,
        "the process's total, not {cost}"
    );
}

#[tokio::test]
async fn the_structured_answer_is_the_last_turn_s() {
    let mut steps = vec![Step::Emit(background_tasks(&[]))];
    steps.extend(follow_up(
        r#"{"word":"PINEAPPLE"}"#,
        json!({"structured_output": {"word": "PINEAPPLE"}}),
    ));
    let scenario = Scenario::background(
        &[background_tasks(&[local_agent("a")])],
        r#"{"word":"NONE"}"#,
        steps,
    );
    let f = RunFixture::with_scenario(&scenario).await;

    let outcome = f.run(structured_request(&f)).await;

    assert_eq!(outcome.result.outcome, Outcome::Completed);
    let [answer] = f.answers().try_into().expect("one answer");
    assert_eq!(answer.data, Some(json!({"word": "PINEAPPLE"})));
}

#[tokio::test]
async fn a_failed_follow_up_fails_the_run() {
    let mut steps = vec![Step::Emit(background_tasks(&[]))];
    steps.extend(follow_up(
        "",
        json!({"subtype": "error_during_execution", "is_error": true, "result": "the tests failed"}),
    ));
    let f = RunFixture::with_scenario(&with_tasks(&[local_agent("a")], steps)).await;

    let outcome = f.run(request()).await;

    assert_eq!(outcome.result.outcome, Outcome::Failed);
    let error = error_event(&f);
    assert_eq!(error.code, ErrorCode::HarnessFailed);
    assert!(
        error.message.contains("the tests failed"),
        "{}",
        error.message
    );
    assert_eq!(f.answers(), []);
}

/// A prompt's turn that fails while background work runs ends the run at once, without waiting
/// for the work: a wait would take the turn the harness takes when the work ends as the run's
/// last, or end at the limit and warn.
#[tokio::test]
async fn a_failed_prompt_turn_does_not_wait() {
    let mut steps = vec![
        Step::Emit(background_tasks(&[local_agent("a")])),
        Step::Emit(json!({
            "type": "result",
            "subtype": "error_during_execution",
            "is_error": true,
            "result": "the model failed",
            "user_message_uuid": "${prompt}",
            "user_message_uuids": ["${prompt}"],
        })),
        Step::Emit(background_tasks(&[])),
    ];
    steps.extend(follow_up("LATE", json!({})));
    let scenario = Scenario::claude_taking(steps);
    let options = ContextOptions {
        background_wait: Some(Duration::from_millis(20)),
        ..ContextOptions::default()
    };
    let f = RunFixture::builder()
        .scenario(&scenario)
        .options(options)
        .build()
        .await;

    let outcome = f.run(request()).await;

    assert_eq!(outcome.result.outcome, Outcome::Failed);
    assert_eq!(f.answers(), [], "the later turn does not answer");
    let stopped: Vec<String> = kinds(&f)
        .into_iter()
        .filter(|kind| kind == "warning background_work_stopped")
        .collect();
    assert_eq!(stopped, Vec::<String>::new(), "{:?}", kinds(&f));
}

#[tokio::test]
async fn an_aborted_follow_up_fails_the_run() {
    let mut steps = vec![Step::Emit(background_tasks(&[]))];
    steps.extend(follow_up(
        "",
        json!({
            "subtype": "error_during_execution",
            "is_error": true,
            "terminal_reason": "aborted_streaming",
        }),
    ));
    let f = RunFixture::with_scenario(&with_tasks(&[local_agent("a")], steps)).await;

    let outcome = f.run(request()).await;

    assert_eq!(outcome.result.outcome, Outcome::Failed);
    assert_eq!(outcome.exit_code(), 1);
    assert_eq!(f.answers(), []);
}

/// A command of the main conversation holds the run until a follow-up, which leaves only a
/// subagent: the limit counts from that turn's end, so the run answers with it.
#[tokio::test]
async fn the_limit_after_a_follow_up_answers_with_it_and_warns() {
    let mut steps = follow_up("LAST", json!({}));
    steps.insert(1, Step::Emit(background_tasks(&[local_agent("a")])));
    let scenario = with_tasks(&[local_bash("b", None)], steps);
    let options = ContextOptions {
        background_wait: Some(Duration::from_millis(20)),
        ..ContextOptions::default()
    };
    let f = RunFixture::builder()
        .scenario(&scenario)
        .options(options)
        .build()
        .await;

    let outcome = f.run(request()).await;

    assert_eq!(outcome.result.outcome, Outcome::Completed);
    assert_eq!(answer_text(&f).as_deref(), Some("LAST"));
    let stopped: Vec<String> = kinds(&f)
        .into_iter()
        .filter(|kind| kind == "warning background_work_stopped")
        .collect();
    assert_eq!(stopped.len(), 1, "{:?}", kinds(&f));
}

#[tokio::test]
async fn a_denial_in_a_follow_up_reaches_the_warning() {
    let mut steps = vec![Step::Emit(background_tasks(&[]))];
    steps.extend(follow_up(
        "DONE",
        json!({"permission_denials": [{"tool_name": "Bash", "tool_use_id": "toolu_9"}]}),
    ));
    let f = RunFixture::with_scenario(&with_tasks(&[local_agent("a")], steps)).await;

    f.run(request()).await;

    let denied = f
        .recorded()
        .iter()
        .find_map(|event| match event {
            Event::Warning(issue) if issue.code == IssueCode::PermissionDenied => {
                Some(issue.message.clone())
            }
            _ => None,
        })
        .expect("the denials");
    assert!(denied.ends_with(": Bash"), "{denied}");
}

#[tokio::test]
async fn no_wait_after_a_prompt_turn_that_misses_the_schema() {
    let mut steps = vec![Step::Emit(background_tasks(&[]))];
    steps.extend(follow_up(
        r#"{"word":"PINEAPPLE"}"#,
        json!({"structured_output": {"word": "PINEAPPLE"}}),
    ));
    let f = RunFixture::with_scenario(&with_tasks(&[local_bash("b", Some("a"))], steps)).await;

    let outcome = f.run(structured_request(&f)).await;

    assert_eq!(outcome.result.outcome, Outcome::Failed);
    let error = error_event(&f);
    assert_eq!(error.code, ErrorCode::OutputSchemaMismatch);
    assert!(
        error
            .message
            .starts_with("the final answer does not match the output schema"),
        "no work was stopped: {}",
        error.message
    );
    assert_eq!(f.answers(), []);
}

/// The steps of a prompt's turn in which the agent's structured answer is refused while `tasks`
/// are listed, `before_end` are written, and the turn ends in text, then `after`.
fn refused(tasks: &[Value], before_end: &[Value], after: Vec<Step>) -> Scenario {
    let mut steps = vec![
        Step::Emit(background_tasks(tasks)),
        Step::Emit(hook_callback("hook-1")),
        Step::expect(json!({"type": "control_response", "response": {
            "request_id": "hook-1",
            "response": {"hookSpecificOutput": {"permissionDecision": "deny"}},
        }})),
    ];
    steps.extend(before_end.iter().cloned().map(Step::Emit));
    steps.push(Step::Emit(named_result("Waiting.", &["${prompt}"])));
    steps.extend(after);
    Scenario::claude_taking(steps)
}

/// The turn Claude Code takes when the work ends, answering `{"word": "DONE"}`.
fn done() -> Vec<Step> {
    follow_up(
        r#"{"word":"DONE"}"#,
        json!({"structured_output": {"word": "DONE"}}),
    )
}

/// The structured answer of the run's one answer.
fn answer_data(f: &RunFixture) -> Option<Value> {
    let [answer] = f.answers().try_into().expect("one answer");
    answer.data
}

#[tokio::test]
async fn a_refused_answer_waits_for_the_agent_s_work() {
    let mut after = vec![Step::Emit(background_tasks(&[]))];
    after.extend(done());
    let scenario = refused(&[local_bash("b", None)], &[], after);
    let f = RunFixture::with_scenario(&scenario).await;

    let outcome = f.run(structured_request(&f)).await;

    assert_eq!(outcome.result.outcome, Outcome::Completed);
    assert_eq!(answer_data(&f), Some(json!({"word": "DONE"})));
}

#[tokio::test]
async fn a_refused_answer_waits_when_the_work_ends_in_its_turn() {
    let scenario = refused(&[local_bash("b", None)], &[background_tasks(&[])], done());
    let f = RunFixture::with_scenario(&scenario).await;

    let outcome = f.run(structured_request(&f)).await;

    assert_eq!(outcome.result.outcome, Outcome::Completed);
    assert_eq!(answer_data(&f), Some(json!({"word": "DONE"})));
}

/// The subagent's command ends during the turn that answers, so the run ends at that turn's
/// settle instead of waiting for it until the limit.
#[tokio::test]
async fn a_refused_answer_waits_when_main_work_ends_beside_a_subagent_s_task() {
    let mut after = done();
    after.insert(1, Step::Emit(background_tasks(&[])));
    let scenario = refused(
        &[local_bash("b", None), local_bash("c", Some("a"))],
        &[background_tasks(&[local_bash("c", Some("a"))])],
        after,
    );
    let f = RunFixture::with_scenario(&scenario).await;

    let outcome = f.run(structured_request(&f)).await;

    assert_eq!(outcome.result.outcome, Outcome::Completed);
    assert_eq!(answer_data(&f), Some(json!({"word": "DONE"})));
}

#[tokio::test]
async fn a_refused_answer_fails_at_the_limit() {
    let scenario = refused(&[local_agent("a")], &[], vec![]);
    let options = ContextOptions {
        background_wait: Some(Duration::from_millis(20)),
        ..ContextOptions::default()
    };
    let f = RunFixture::builder()
        .scenario(&scenario)
        .options(options)
        .build()
        .await;

    let outcome = f.run(structured_request(&f)).await;

    assert_eq!(outcome.result.outcome, Outcome::Failed);
    let error = error_event(&f);
    assert_eq!(error.code, ErrorCode::OutputSchemaMismatch);
    assert!(
        error.message.starts_with("Pandra refuses the agent's structured answers while its background work runs, and that work was stopped "),
        "{}",
        error.message
    );
    assert!(
        error
            .message
            .contains("the final answer does not match the output schema"),
        "{}",
        error.message
    );
    assert_eq!(
        error.details.as_ref().map(|details| &details["answer"]),
        Some(&json!("Waiting."))
    );
    assert_eq!(
        error.details.as_ref().map(|details| &details["errors"]),
        Some(&json!([
            "the answer is not JSON: expected value at line 1 column 1"
        ]))
    );
    let stopped: Vec<String> = kinds(&f)
        .into_iter()
        .filter(|kind| kind == "warning background_work_stopped")
        .collect();
    assert_eq!(stopped.len(), 1, "{:?}", kinds(&f));
}

/// A resume after background commands were left running: Claude Code answers its notice about
/// them with "No response requested." before it takes the prompt, and that turn's result, with
/// an empty answer, arrives after the prompt's first tool call. The run answers with the
/// prompt's own result, never `output_schema_mismatch` for the empty one.
#[tokio::test]
async fn an_orphan_notice_s_turn_does_not_answer_the_prompt() {
    let mut before: Vec<Value> = follow_up("No response requested.", json!({"result": ""}))
        .into_iter()
        .map(|step| match step {
            Step::Emit(line) => line,
            other => panic!("a step that writes a line: {other:?}"),
        })
        .collect();
    let notice_result = before.pop().expect("the notice's result");
    before.push(json!({
        "type": "assistant",
        "message": {"role": "assistant", "content": [
            {"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {"command": "ls"}},
        ]},
    }));
    before.push(notice_result);
    let scenario = Scenario::background(&before, r#"{"word":"DONE"}"#, vec![]);
    let f = RunFixture::with_scenario(&scenario).await;

    let outcome = f.run(structured_request(&f)).await;

    assert_eq!(outcome.result.outcome, Outcome::Completed);
    let [answer] = f.answers().try_into().expect("one answer");
    assert_eq!(answer.data, Some(json!({"word": "DONE"})));
}

/// The prompt's answer passes, a follow-up ends in text while work remains, and a later turn
/// passes: the text does not end the wait, and the run answers with the later turn.
#[tokio::test]
async fn a_follow_up_in_text_does_not_end_the_wait() {
    let mut steps = follow_up("PINEAPPLE", json!({}));
    steps.push(Step::Emit(background_tasks(&[])));
    steps.extend(follow_up(
        r#"{"word":"LATER"}"#,
        json!({"structured_output": {"word": "LATER"}}),
    ));
    let scenario = Scenario::background(
        &[background_tasks(&[local_agent("a")])],
        r#"{"word":"NONE"}"#,
        steps,
    );
    let f = RunFixture::with_scenario(&scenario).await;

    let outcome = f.run(structured_request(&f)).await;

    assert_eq!(outcome.result.outcome, Outcome::Completed);
    let [answer] = f.answers().try_into().expect("one answer");
    assert_eq!(answer.data, Some(json!({"word": "LATER"})));
}

/// Claude Code 2.1.327 can end its last turn in text after earlier turns gave structured
/// answers: the run answers with the latest structured answer that matches the schema.
#[tokio::test]
async fn a_last_turn_in_text_keeps_the_latest_structured_answer() {
    let mut steps = follow_up(
        r#"{"word":"PINEAPPLE"}"#,
        json!({"structured_output": {"word": "PINEAPPLE"}}),
    );
    steps.push(Step::Emit(background_tasks(&[])));
    steps.extend(follow_up("PINEAPPLE", json!({})));
    let scenario = Scenario::background(
        &[background_tasks(&[local_agent("a")])],
        r#"{"word":"NONE"}"#,
        steps,
    );
    let f = RunFixture::with_scenario(&scenario).await;

    let outcome = f.run(structured_request(&f)).await;

    assert_eq!(outcome.result.outcome, Outcome::Completed);
    assert_eq!(outcome.exit_code(), 0);
    let [answer] = f.answers().try_into().expect("one answer");
    assert_eq!(answer.data, Some(json!({"word": "PINEAPPLE"})));
}

/// A last turn whose structured answer the schema refuses does not replace the latest one it
/// accepts.
#[tokio::test]
async fn a_last_structured_answer_the_schema_refuses_keeps_the_latest_accepted() {
    let mut steps = follow_up(
        r#"{"word":"PINEAPPLE"}"#,
        json!({"structured_output": {"word": "PINEAPPLE"}}),
    );
    steps.push(Step::Emit(background_tasks(&[])));
    steps.extend(follow_up(
        r#"{"word":42}"#,
        json!({"structured_output": {"word": 42}}),
    ));
    let scenario = Scenario::background(
        &[background_tasks(&[local_agent("a")])],
        r#"{"word":"NONE"}"#,
        steps,
    );
    let f = RunFixture::with_scenario(&scenario).await;

    let outcome = f.run(structured_request(&f)).await;

    assert_eq!(outcome.result.outcome, Outcome::Completed);
    let [answer] = f.answers().try_into().expect("one answer");
    assert_eq!(answer.data, Some(json!({"word": "PINEAPPLE"})));
}

/// Ctrl-C or `pandra session stop` while the run waits: the run has said that it waits, and it
/// ends `interrupted` with exit code 130 and no answer, although its prompt's turn answered.
#[tokio::test]
async fn cancelling_the_wait_ends_the_run_interrupted_without_an_answer() {
    let f = RunFixture::with_scenario(&with_tasks(&[local_bash("b", None)], Vec::new())).await;

    let watch = async {
        let started = Instant::now();
        let waiting = loop {
            let waits = f.with_events(|events| {
                events
                    .iter()
                    .any(|event| matches!(event, Event::BackgroundWait))
            });
            if waits {
                break true;
            }
            if started.elapsed() > PATIENCE {
                break false;
            }
            tokio::time::sleep(POLL).await;
        };
        f.cancel().cancel();
        waiting
    };
    let (outcome, waiting) = tokio::join!(f.run(request()), watch);

    assert!(waiting, "the run said that it waits: {:?}", kinds(&f));
    assert_eq!(outcome.result.outcome, Outcome::Interrupted);
    assert_eq!(outcome.exit_code(), 130);
    assert_eq!(f.answers(), Vec::new());
}
