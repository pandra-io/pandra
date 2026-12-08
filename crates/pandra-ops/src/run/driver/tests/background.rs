//! The wait for the harness's background work after a turn: what ends it, and what stops it.

use pandra_harness::{BackgroundTasks, BackgroundWork};
use pandra_test_support::{background_tasks, follow_up, local_agent, local_bash};

use super::*;
use crate::run::driver::background::Waited;
use crate::run::schema::{AnswerValidator, OutputSchema};

/// A deadline a row expects to pass.
const DEADLINE: Duration = Duration::from_millis(20);

/// Limits whose waits for background work are all ones a row must skip.
fn waiting() -> DriverLimits {
    DriverLimits {
        background_idle: LONG,
        follow_settle: LONG,
        ..limits()
    }
}

/// The lines `steps` write, for the lines before the prompt's answer.
fn emitted(steps: Vec<Step>) -> Vec<Value> {
    steps
        .into_iter()
        .map(|step| match step {
            Step::Emit(line) => line,
            other => panic!("a step that writes a line: {other:?}"),
        })
        .collect()
}

/// A follow-up's `system/init`, the start of a turn the harness takes by itself.
fn follow_up_init() -> Step {
    follow_up("unused", json!({})).swap_remove(0)
}

/// A fixture whose harness plays `scenario`, ready with `limits`, after the prompt's turn, which
/// it returns.
async fn after_turn(
    scenario: &Scenario,
    limits: DriverLimits,
) -> (Fixture, HarnessFixture, Controller, TurnEnd) {
    let (mut f, harness) = Fixture::new(scenario).await;
    let mut controller = f.ready(limits).await;
    let turn = bounded(f.submit(&mut controller))
        .await
        .expect("the prompt's turn ends");
    assert_eq!(turn.answer.as_deref(), Some("NONE"));
    (f, harness, controller, turn)
}

/// The next end of the wait for background work.
async fn wait(f: &mut Fixture, controller: &mut Controller) -> Result<Waited, DriveError> {
    bounded(controller.wait_background(&f.cx, &mut f.run, &f.session)).await
}

/// The answer of a turn the harness took by itself.
fn follow_up_answer(waited: Result<Waited, DriveError>, context: &str) -> Option<String> {
    match waited {
        Ok(Waited::Turn(turn)) => turn.answer,
        other => panic!("{context}: a follow-up's turn: {other:?}"),
    }
}

#[tokio::test]
async fn a_follow_up_turn_ends_the_wait() {
    let mut before_follow_up = vec![Step::Emit(background_tasks(&[]))];
    before_follow_up.extend(follow_up("PINEAPPLE", json!({})));

    let mut during_follow_up = follow_up("PINEAPPLE", json!({}));
    during_follow_up.insert(1, Step::Emit(background_tasks(&[])));

    let mut transient_empty = vec![
        Step::Emit(background_tasks(&[])),
        Step::Emit(background_tasks(&[local_agent("a")])),
        Step::Emit(background_tasks(&[])),
    ];
    transient_empty.extend(follow_up("PINEAPPLE", json!({})));

    for (name, steps) in [
        ("task ends before follow-up", before_follow_up),
        ("task ends during follow-up", during_follow_up),
        ("transient empty list before follow-up", transient_empty),
    ] {
        let scenario =
            Scenario::background(&[background_tasks(&[local_agent("a")])], "NONE", steps);
        let (mut f, _harness, mut controller, _) = after_turn(&scenario, waiting()).await;

        let answer = follow_up_answer(wait(&mut f, &mut controller).await, name);
        assert_eq!(answer.as_deref(), Some("PINEAPPLE"), "{name}");
        // Another turn of the harness's own may start just after, so the wait settles first.
        assert_eq!(
            controller.background,
            BackgroundWork {
                tasks: BackgroundTasks::JustEnded,
                in_turn: false
            },
            "{name}"
        );
    }
}

#[tokio::test]
async fn the_limit_ends_an_idle_wait() {
    let scenario = Scenario::background(&[background_tasks(&[local_agent("a")])], "NONE", vec![]);
    let limits = DriverLimits {
        background_idle: DEADLINE,
        ..waiting()
    };
    let (mut f, _harness, mut controller, _) = after_turn(&scenario, limits).await;

    let waited = wait(&mut f, &mut controller).await;
    assert!(matches!(waited, Ok(Waited::Elapsed)), "{waited:?}");
}

#[tokio::test]
async fn the_settle_ends_the_wait_when_no_turn_starts() {
    let before = [background_tasks(&[local_agent("a")]), background_tasks(&[])];
    let scenario = Scenario::background(&before, "NONE", vec![]);
    let limits = DriverLimits {
        follow_settle: DEADLINE,
        ..waiting()
    };
    let (mut f, _harness, mut controller, _) = after_turn(&scenario, limits).await;

    let waited = wait(&mut f, &mut controller).await;
    assert!(matches!(waited, Ok(Waited::Settled)), "{waited:?}");
}

/// A main command and a subagent's command, then the subagent's alone, during the prompt's turn,
/// which gave no answer the schema accepts: the wait ends at the settle after the turn, not at
/// the limit, also when the subagent's command ends during the settle.
#[tokio::test]
async fn a_main_task_that_ended_beside_a_subagent_s_settles_without_an_answer() {
    for (name, after) in [
        ("the subagent's command stays", vec![]),
        (
            "the subagent's command ends during the settle",
            vec![Step::Emit(background_tasks(&[]))],
        ),
    ] {
        let before = [
            background_tasks(&[local_bash("b", None), local_bash("c", Some("a"))]),
            background_tasks(&[local_bash("c", Some("a"))]),
        ];
        let scenario = Scenario::background(&before, "NONE", after);
        let limits = DriverLimits {
            follow_settle: Duration::from_millis(300),
            background_idle: Duration::from_secs(2),
            ..waiting()
        };
        let (mut f, _harness, mut controller, _) = after_turn(&scenario, limits).await;
        let schema = OutputSchema {
            value: json!({"type": "object"}),
            sha256: String::new(),
            bytes: Vec::new(),
        };
        let validator = AnswerValidator::new(&schema).expect("the schema compiles");
        controller.check_answers(Arc::new(validator));

        let waited = wait(&mut f, &mut controller).await;
        assert!(matches!(waited, Ok(Waited::Settled)), "{name}: {waited:?}");
    }
}

#[tokio::test]
async fn cancelling_between_turns_stops_the_harness_at_once() {
    let scenario = Scenario::background(
        &[background_tasks(&[local_agent("a")])],
        "NONE",
        vec![Step::WaitSignal, Step::Exit(0)],
    );
    let (mut f, _harness, mut controller, _) = after_turn(&scenario, waiting()).await;

    f.cancel.cancel();
    let error = wait(&mut f, &mut controller).await.expect_err("stopping");
    // The harness exits 0 on SIGTERM.
    assert_eq!(
        error.end().map(|end| end.exit.status),
        Some(ExitStatus::Code(0))
    );
    assert_eq!(code(error), ErrorCode::Interrupted);
}

#[tokio::test]
async fn cancelling_a_follow_up_stops_the_harness_at_once() {
    let mut steps = follow_up("working", json!({}));
    steps.truncate(2);
    steps.extend([Step::WaitSignal, Step::Exit(0)]);
    let scenario = Scenario::background(&[background_tasks(&[local_agent("a")])], "NONE", steps);
    let (mut f, _harness, mut controller, _) = after_turn(&scenario, waiting()).await;

    let events = Arc::clone(&f.events);
    let cancel = f.cancel.clone();
    let (waited, ()) = tokio::join!(wait(&mut f, &mut controller), async move {
        bounded(async {
            let working = Event::Activity(ConversationUpdate::AgentMessage {
                text: "working".to_owned(),
            });
            while !events.0.lock().expect("not poisoned").contains(&working) {
                tokio::time::sleep(POLL).await;
            }
        })
        .await;
        cancel.cancel();
    });
    let error = waited.expect_err("stopping");
    assert_eq!(code(error), ErrorCode::Interrupted);
}

#[tokio::test]
async fn the_harness_exiting_between_turns_ends_the_wait() {
    let scenario = Scenario::background(
        &[background_tasks(&[local_agent("a")])],
        "NONE",
        vec![Step::Exit(0)],
    );
    let (mut f, _harness, mut controller, _) = after_turn(&scenario, waiting()).await;

    let waited = wait(&mut f, &mut controller).await;
    assert!(matches!(waited, Ok(Waited::Exited)), "{waited:?}");
}

#[tokio::test]
async fn the_harness_exiting_in_a_follow_up_fails() {
    let scenario = Scenario::background(
        &[background_tasks(&[local_agent("a")])],
        "NONE",
        vec![follow_up_init(), Step::Exit(0)],
    );
    let (mut f, _harness, mut controller, _) = after_turn(&scenario, waiting()).await;

    let error = wait(&mut f, &mut controller).await.expect_err("exited");
    assert_eq!(code(error), ErrorCode::HarnessExited);
}

#[tokio::test]
async fn a_follow_up_during_the_prompt_s_turn_adds_its_usage() {
    let usage = json!({
        "input_tokens": 20,
        "output_tokens": 7,
        "cache_creation_input_tokens": 0,
        "cache_read_input_tokens": 0,
    });
    let before = emitted(follow_up("noticed", json!({ "usage": usage })));
    let scenario = Scenario::background(&before, "NONE", vec![]);
    let (_f, _harness, _controller, turn) = after_turn(&scenario, waiting()).await;

    assert_eq!(
        (turn.usage.input_tokens, turn.usage.output_tokens),
        (Some(30), Some(12))
    );
}

/// A question the harness asks in a turn it took by itself is answered as in a headless run,
/// and the turn goes on to its end.
#[tokio::test]
async fn a_request_in_a_follow_up_is_answered() {
    let mut steps = follow_up("PINEAPPLE", json!({}));
    steps.splice(
        1..1,
        [
            Step::Emit(json!({
                "type": "control_request",
                "request_id": "perm-1",
                "request": {"subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "ls"}},
            })),
            Step::Expect {
                pattern: json!({"type": "control_response", "response": {"request_id": "perm-1"}}),
                bind: BTreeMap::new(),
                ack: None,
            },
        ],
    );
    let scenario = Scenario::background(&[background_tasks(&[local_agent("a")])], "NONE", steps);
    let (mut f, harness, mut controller, _) = after_turn(&scenario, waiting()).await;

    let answer = follow_up_answer(
        wait(&mut f, &mut controller).await,
        "permission request during wait",
    );

    assert_eq!(answer.as_deref(), Some("PINEAPPLE"));
    assert_eq!(
        received(&harness),
        ["initialize", "user", "control_response"]
    );
}

/// A rejected login in a turn the harness took by itself fails the run at once, with nothing of
/// that turn kept.
#[tokio::test]
async fn a_rejected_login_in_a_follow_up_fails_at_once() {
    let mut steps = follow_up("PINEAPPLE", json!({}));
    steps.insert(
        1,
        Step::Emit(json!({
            "type": "system",
            "subtype": "api_retry",
            "attempt": 1,
            "max_retries": 10,
            "error_status": 401,
            "error": "authentication_failed",
        })),
    );
    let scenario = Scenario::background(&[background_tasks(&[local_agent("a")])], "NONE", steps);
    let (mut f, _harness, mut controller, _) = after_turn(&scenario, waiting()).await;

    let error = wait(&mut f, &mut controller)
        .await
        .expect_err("the login was rejected");

    assert_eq!(code(error), ErrorCode::HarnessAuthenticationFailed);
}
