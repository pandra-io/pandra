//! Relaying the harness's requests: prompts that share one process, requests relayed to the
//! caller and answered, withdrawn, or cancelled, and what a full queue or a dropped receiver answers.

use super::*;

/// The request a relayed permission row's harness asks: may `ls` run as the call `toolu_1`.
fn permission_request() -> Step {
    Step::Emit(json!({
        "type": "control_request",
        "request_id": "perm-1",
        "request": {
            "subtype": "can_use_tool",
            "tool_name": "Bash",
            "input": {"command": "ls"},
            "tool_use_id": "toolu_1",
        },
    }))
}

/// Reads the answer to [`permission_request`], which must be `behavior`.
fn expect_decision(behavior: &str) -> Step {
    Step::Expect {
        pattern: json!({
            "type": "control_response",
            "response": {"request_id": "perm-1", "response": {"behavior": behavior}},
        }),
        bind: BTreeMap::new(),
        ack: None,
    }
}

/// The steps of [`Scenario::answer`] after the turn started: the answer `text`, the result,
/// and the wait for the input to close.
fn answered(text: &str) -> Vec<Step> {
    let scenario = Scenario::answer(text);
    let started = scenario
        .steps
        .iter()
        .position(|step| matches!(step, Step::Emit(line) if line["subtype"] == "init"))
        .expect("the turn starts");
    scenario.steps[started + 1..].to_vec()
}

/// The steps of [`Scenario::answer`] from reading the prompt on, without its
/// acknowledgement: another prompt that the harness answers with `text`.
fn another_prompt(text: &str) -> Vec<Step> {
    let scenario = Scenario::answer(text);
    let prompt = scenario
        .steps
        .iter()
        .position(|step| matches!(step, Step::Expect { pattern, .. } if pattern["type"] == "user"))
        .expect("the prompt is read");
    let mut steps = scenario.steps[prompt..].to_vec();
    if let Step::Expect { ack, .. } = &mut steps[0] {
        *ack = None;
    }
    steps
}

/// The steps of [`Scenario::slow_until_interrupt`] from reading the interrupt to the end of
/// the interrupted turn, before the wait for the input to close.
fn interrupted_turn() -> Vec<Step> {
    let scenario = Scenario::slow_until_interrupt();
    let interrupt = scenario
        .steps
        .iter()
        .position(|step| {
            matches!(step, Step::Expect { pattern, .. } if pattern["request"]["subtype"] == "interrupt")
        })
        .expect("the interrupt is read");
    let ends = [Step::WaitEof, Step::Exit(0)];
    assert!(scenario.steps.ends_with(&ends), "{:?}", scenario.steps);
    scenario.steps[interrupt..scenario.steps.len() - ends.len()].to_vec()
}

/// The controller of `f`'s harness, ready, relaying its requests to the returned receiver.
async fn relaying(
    f: &mut Fixture,
    limits: DriverLimits,
) -> (Controller, mpsc::Receiver<RelayedRequest>) {
    let mut controller = f.ready(limits).await;
    let (requests, receiver) = Requests::relay();
    controller.set_requests(requests);
    (controller, receiver)
}

#[tokio::test]
async fn two_prompts_share_one_process() {
    let scenario = ending(Scenario::answer("one"), another_prompt("two"));
    let (mut f, harness) = Fixture::new(&scenario).await;
    let mut controller = f.ready(limits()).await;

    let first = bounded(f.submit(&mut controller))
        .await
        .expect("the first turn");
    let second = bounded(f.submit(&mut controller))
        .await
        .expect("the second turn");

    assert_eq!(first.answer.as_deref(), Some("one"));
    assert_eq!(second.answer.as_deref(), Some("two"));
    assert_eq!(received(&harness), ["initialize", "user", "user"]);
}

#[tokio::test]
async fn a_relayed_request_reaches_the_caller() {
    let mut tail = vec![permission_request(), expect_decision("allow")];
    tail.extend(answered("done"));
    let (mut f, harness) = Fixture::new(&after_prompt(tail)).await;
    let (mut controller, mut receiver) = relaying(&mut f, limits()).await;

    let (submitted, request) = tokio::join!(bounded(f.submit(&mut controller)), async {
        let relayed = receiver.recv().await.expect("a relayed request");
        let request = relayed.request.clone();
        let allow = RequestAnswer::Allow {
            scope: pandra_harness::AllowScope::Once,
        };
        relayed.answer.send(allow).expect("the turn waits");
        request
    });

    // The fake harness reads the allow, as the codec writes it, before it ends the turn.
    let turn = submitted.expect("the turn ends");
    assert_eq!(turn.outcome, Outcome::Completed);
    let HarnessRequest::Permission { tool, call, .. } = request else {
        panic!("a permission request: {request:?}");
    };
    assert_eq!((tool.as_str(), call.as_deref()), ("Bash", Some("toolu_1")));
    assert_eq!(
        received(&harness),
        ["initialize", "user", "control_response"]
    );
}

#[tokio::test]
async fn a_withdrawn_request_is_no_longer_relayed() {
    let mut tail = vec![
        permission_request(),
        Step::Emit(json!({"type": "control_cancel_request", "request_id": "perm-1"})),
        // The turn goes on only once the caller saw the withdrawal.
        Step::WaitFile("release".to_owned()),
    ];
    tail.extend(answered("done"));
    let (mut f, harness) = Fixture::new(&after_prompt(tail)).await;
    let (mut controller, mut receiver) = relaying(&mut f, limits()).await;
    let release = harness.path_dir().join("release");

    let (submitted, ()) = tokio::join!(bounded(f.submit(&mut controller)), async {
        let mut relayed = receiver.recv().await.expect("a relayed request");
        // The caller learns that nobody waits for its answer any more, while the turn runs.
        bounded(relayed.answer.closed()).await;
        fs::write(&release, "").expect("release the harness");
    });

    assert_eq!(
        submitted.expect("the turn ends").outcome,
        Outcome::Completed
    );
    assert_eq!(
        received(&harness),
        ["initialize", "user"],
        "no answer to the withdrawn request"
    );
}

#[tokio::test]
async fn a_turn_cancel_keeps_the_harness() {
    let scenario = ending(Scenario::slow_until_interrupt(), another_prompt("again"));
    let (mut f, harness) = Fixture::new(&scenario).await;
    let mut controller = f.ready(limits()).await;
    let ack = harness.path_dir().join(PROMPT_ACK);
    let turn_cancel = CancelToken::new();

    let (cancelled, ()) = tokio::join!(
        bounded(f.submit_with(&mut controller, &turn_cancel)),
        async {
            acknowledged(ack).await;
            turn_cancel.cancel();
        }
    );
    let next = bounded(f.submit(&mut controller)).await;

    assert_eq!(
        cancelled.expect("the cancelled turn ends").outcome,
        Outcome::Interrupted
    );
    assert!(!controller.is_stopped(), "the harness stays");
    assert_eq!(
        next.expect("the next turn").answer.as_deref(),
        Some("again")
    );
    assert_eq!(
        received(&harness),
        ["initialize", "user", "interrupt", "user"]
    );
}

#[tokio::test]
async fn a_cancel_while_a_request_waits_answers_it() {
    let mut tail = vec![permission_request(), expect_decision("deny")];
    tail.extend(interrupted_turn());
    tail.extend([Step::WaitEof, Step::Exit(0)]);
    let (mut f, harness) = Fixture::new(&after_prompt(tail)).await;
    let (mut controller, mut receiver) = relaying(&mut f, limits()).await;
    let turn_cancel = CancelToken::new();

    // The caller never answers; it cancels the turn instead.
    let (submitted, unanswered) = tokio::join!(
        bounded(f.submit_with(&mut controller, &turn_cancel)),
        async {
            let relayed = receiver.recv().await.expect("a relayed request");
            turn_cancel.cancel();
            relayed
        }
    );

    let turn = submitted.expect("the cancelled turn ends");
    assert_eq!(turn.outcome, Outcome::Interrupted);
    assert_eq!(
        received(&harness),
        ["initialize", "user", "control_response", "interrupt"]
    );
    let late = RequestAnswer::Allow {
        scope: pandra_harness::AllowScope::Once,
    };
    assert!(
        unanswered.answer.send(late).is_err(),
        "nobody waits for a late answer"
    );
}

#[tokio::test]
async fn an_ignored_interrupt_stops_the_harness() {
    let scenario = after_prompt([
        expect_interrupt(),
        Step::WaitEof,
        Step::WaitSignal,
        Step::Exit(0),
    ]);
    let (mut f, harness) = Fixture::new(&scenario).await;
    let mut controller = f
        .ready(DriverLimits {
            interrupt_grace: SHORT,
            ..limits()
        })
        .await;
    let ack = harness.path_dir().join(PROMPT_ACK);
    let turn_cancel = CancelToken::new();

    let (submitted, ()) = tokio::join!(
        bounded(f.submit_with(&mut controller, &turn_cancel)),
        async {
            acknowledged(ack).await;
            turn_cancel.cancel();
        }
    );

    assert_eq!(
        code(submitted.expect_err("stopped")),
        ErrorCode::Interrupted
    );
    assert!(controller.is_stopped(), "nothing more can be submitted");
}

#[tokio::test]
async fn a_full_relay_queue_answers_headless() {
    // The caller takes none: the queue fills, and the next request is answered at once.
    let count = RELAY_QUEUE + 1;
    let mut tail: Vec<Step> = (1..=count)
        .map(|n| {
            Step::Emit(json!({
                "type": "control_request",
                "request_id": format!("perm-{n}"),
                "request": {"subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "ls"}},
            }))
        })
        .collect();
    tail.push(Step::Expect {
        pattern: json!({
            "type": "control_response",
            "response": {"request_id": format!("perm-{count}"), "response": {"behavior": "deny"}},
        }),
        bind: BTreeMap::new(),
        ack: None,
    });
    tail.extend(answered("done"));
    let (mut f, harness) = Fixture::new(&after_prompt(tail)).await;
    let (mut controller, receiver) = relaying(&mut f, limits()).await;

    let turn = bounded(f.submit(&mut controller))
        .await
        .expect("the turn ends");

    assert_eq!(turn.outcome, Outcome::Completed);
    assert_eq!(
        received(&harness),
        ["initialize", "user", "control_response"],
        "only the request past the queue was answered"
    );
    drop(receiver);
}

fn denied_permission_scenario() -> Scenario {
    let mut tail = vec![permission_request(), expect_decision("deny")];
    tail.extend(answered("done"));
    after_prompt(tail)
}

#[tokio::test]
async fn a_dropped_answer_is_a_headless_answer() {
    let (mut f, _harness) = Fixture::new(&denied_permission_scenario()).await;
    let (mut controller, mut receiver) = relaying(&mut f, limits()).await;

    let (submitted, ()) = tokio::join!(bounded(f.submit(&mut controller)), async {
        drop(receiver.recv().await.expect("a relayed request"));
    });

    assert_eq!(
        submitted.expect("the turn ends").outcome,
        Outcome::Completed
    );
}

#[tokio::test]
async fn a_dropped_receiver_answers_headless() {
    let (mut f, _harness) = Fixture::new(&denied_permission_scenario()).await;
    let (mut controller, receiver) = relaying(&mut f, limits()).await;
    drop(receiver);

    let turn = bounded(f.submit(&mut controller))
        .await
        .expect("the turn ends");

    assert_eq!(turn.outcome, Outcome::Completed);
}

#[tokio::test]
async fn an_answer_that_does_not_fit_is_a_headless_answer() {
    let (mut f, _harness) = Fixture::new(&denied_permission_scenario()).await;
    let (mut controller, mut receiver) = relaying(&mut f, limits()).await;

    let (submitted, ()) = tokio::join!(bounded(f.submit(&mut controller)), async {
        let relayed = receiver.recv().await.expect("a relayed request");
        // Questions' answer, to a permission request.
        relayed
            .answer
            .send(RequestAnswer::Cancel)
            .expect("the turn waits");
    });

    assert_eq!(
        submitted.expect("the turn ends").outcome,
        Outcome::Completed
    );
}
