//! A turn from prompt to end: its answer and usage, the effort sent, a failed or refused turn,
//! an authentication retry, interrupts, subagent threads, and a prompt sent during a turn.

use super::*;

fn usage(input: u64, output: u64) -> Usage {
    Usage {
        input_tokens: Some(input),
        output_tokens: Some(output),
        cached_input_tokens: Some(0),
        cost_usd: None,
    }
}

#[test]
fn a_completed_turn_answers_and_counts_usage() {
    let mut replay = Replay::ready("turn-completed", codec(new_conversation(), None, None));
    let submission = submission(4);

    replay
        .submit(&submission, "Look around and answer")
        .expect("ready");
    replay.feed_until(is_turn_end);

    assert_eq!(replay.seen.written, replay.recorded("turn/start"));
    let accepted_then_persisted: Vec<&CodecEvent> = replay
        .seen
        .events
        .iter()
        .filter(|event| matches!(event, CodecEvent::Accepted { .. } | CodecEvent::Persisted))
        .collect();
    assert_eq!(
        accepted_then_persisted,
        [&CodecEvent::Accepted { submission }, &CodecEvent::Persisted]
    );
    assert_eq!(
        replay.activity(),
        vec![
            ConversationUpdate::Plan {
                entries: vec![
                    PlanEntry {
                        content: "Look around".to_owned(),
                        priority: PlanPriority::Medium,
                        status: PlanStatus::InProgress,
                    },
                    PlanEntry {
                        content: "Answer".to_owned(),
                        priority: PlanPriority::Medium,
                        status: PlanStatus::Pending,
                    },
                ],
            },
            ConversationUpdate::ToolCall {
                id: "call_exec".to_owned(),
                title: "exec_command: echo hello".to_owned(),
                kind: ToolKind::Execute,
                status: ToolStatus::InProgress,
                input: None,
            },
            ConversationUpdate::ToolCallUpdate {
                id: "call_exec".to_owned(),
                status: ToolStatus::Completed,
                output: Some(Value::from("hello\n")),
            },
            ConversationUpdate::AgentMessage {
                text: "The directory says hello".to_owned(),
            },
        ]
    );
    assert_eq!(
        replay.turn_end(),
        TurnEnd {
            submission: Some(submission),
            outcome: Outcome::Completed,
            answer: Some("The directory says hello".to_owned()),
            structured: None,
            usage: usage(300, 11),
            failure: None,
        }
    );
}

#[test]
fn a_resumed_turn_counts_only_its_own_usage() {
    // The resumed thread reports its totals so far (100 in, 5 out) after the harness is ready,
    // and the driver submits at once; a turn after the resume counts the totals after it minus
    // those, not the totals and not the last request's.
    let mut replay = Replay::ready("start-resume", {
        let lines = transcript("start-resume");
        codec(
            ConversationStart::Resume {
                session: session(),
                native: thread_id(&lines),
            },
            None,
            None,
        )
    });
    replay.submit(&submission(5), "Again").expect("ready");
    replay.feed_until(|_| false);
    let mut io = CodecIo::default();
    let usage_line = format!(
        r#"{{"method":"thread/tokenUsage/updated","params":{{"threadId":"{}","turnId":"t2","tokenUsage":{{"total":{{"totalTokens":160,"inputTokens":150,"cachedInputTokens":20,"outputTokens":10,"reasoningOutputTokens":0}},"last":{{"totalTokens":77,"inputTokens":70,"cachedInputTokens":0,"outputTokens":7,"reasoningOutputTokens":0}}}}}}}}"#,
        thread_id(&replay.lines)
    );
    let turn = replay.seen.written[0]["id"].clone();
    for line in [
        format!(
            r#"{{"id":{turn},"result":{{"turn":{{"id":"t2","items":[],"status":"inProgress","error":null}}}}}}"#
        ),
        usage_line,
        format!(
            r#"{{"method":"turn/completed","params":{{"threadId":"{}","turn":{{"id":"t2","items":[],"status":"completed","error":null}}}}}}"#,
            thread_id(&replay.lines)
        ),
    ] {
        replay
            .codec
            .receive(line.as_bytes(), &mut io)
            .expect("a line Codex could write");
        replay.seen.take(&mut io);
    }

    assert_eq!(
        replay.turn_end().usage,
        Usage {
            input_tokens: Some(50),
            output_tokens: Some(5),
            cached_input_tokens: Some(20),
            cost_usd: None,
        }
    );
}

#[test]
fn a_failed_turn_reports_the_error() {
    let mut replay = Replay::ready("turn-failed", codec(new_conversation(), None, None));
    let submission = submission(4);

    replay.submit(&submission, "Say hi").expect("ready");
    replay.feed_until(is_turn_end);

    let end = replay.turn_end();
    assert_eq!(end.outcome, Outcome::Failed);
    assert_eq!(end.answer, None);
    assert_eq!(
        end.failure,
        Some(HarnessFailure {
            kind: FailureKind::Api,
            message: r#"{"error": {"message": "The model rejected the request", "type": "invalid_request_error", "code": "bad_request"}}"#.to_owned(),
        })
    );
}

#[test]
fn a_model_codex_does_not_have_is_a_model_not_found_failure() {
    let mut replay = Replay::ready("model-not-found", codec(new_conversation(), None, None));

    replay.submit(&submission(4), "Say hi").expect("ready");
    replay.feed_until(is_turn_end);

    let end = replay.turn_end();
    assert_eq!(end.outcome, Outcome::Failed);
    assert_eq!(
        end.failure.map(|failure| failure.kind),
        Some(FailureKind::ModelNotFound)
    );
}

#[test]
fn an_interrupt_waits_for_the_turn_id() {
    let mut replay = Replay::ready("turn-interrupted", codec(new_conversation(), None, None));
    let submission = submission(4);
    replay.submit(&submission, "Sleep").expect("ready");

    replay.interrupt().expect("a turn was started");
    let before_the_id = replay.seen.written.len();
    replay.feed_until(|event| matches!(event, CodecEvent::Accepted { .. }));
    replay.feed_until(is_turn_end);

    assert_eq!(
        before_the_id, 1,
        "only turn/start before the turn's ID arrived"
    );
    let interrupts: Vec<Value> = replay
        .seen
        .written
        .iter()
        .filter(|line| line["method"] == "turn/interrupt")
        .cloned()
        .collect();
    let mut recorded = replay.recorded("turn/interrupt");
    recorded[0]["id"] = replay.seen.written[1]["id"].clone();
    assert_eq!(interrupts, recorded);
    assert_eq!(replay.turn_end().outcome, Outcome::Interrupted);
}

#[test]
fn an_interrupt_after_the_end_writes_nothing() {
    let mut replay = Replay::ready("start-new", codec(new_conversation(), None, None));
    replay.submit(&submission(4), "Say hi").expect("ready");
    replay.feed_until(is_turn_end);
    let written = replay.seen.written.len();

    let result = replay.interrupt();

    assert_eq!(result, Err(CodecError::OutOfOrder));
    assert_eq!(replay.seen.written.len(), written);
}

#[test]
fn a_subagent_thread_is_ignored() {
    let mut replay = Replay::ready("subagent-thread", codec(new_conversation(), None, None));

    replay
        .submit(&submission(4), "spawn a helper and answer")
        .expect("ready");
    replay.feed_until(is_turn_end);

    assert_eq!(
        replay.turn_end().answer.as_deref(),
        Some("The parent answers")
    );
    let messages: Vec<ConversationUpdate> = replay
        .activity()
        .into_iter()
        .filter(|update| matches!(update, ConversationUpdate::AgentMessage { .. }))
        .collect();
    assert_eq!(
        messages,
        vec![ConversationUpdate::AgentMessage {
            text: "The parent answers".to_owned()
        }]
    );
}

#[test]
fn a_prompt_during_a_turn_is_refused() {
    let mut replay = Replay::ready("start-new", codec(new_conversation(), None, None));
    replay.submit(&submission(4), "Say hi").expect("ready");
    let before_the_answer = replay.submit(&submission(8), "Steer it");
    replay.feed_until(|event| matches!(event, CodecEvent::Accepted { .. }));
    let written = replay.seen.written.len();

    let second = replay.submit(&submission(9), "Steer it");
    replay.feed_until(is_turn_end);

    assert_eq!(before_the_answer, Err(CodecError::OutOfOrder));
    assert_eq!(written, 1, "only the first turn/start");
    assert_eq!(second, Err(CodecError::OutOfOrder));
    assert_eq!(replay.seen.written.len(), written, "nothing written");
    assert_eq!(replay.turn_end().answer.as_deref(), Some("Hi there"));
}

#[test]
fn the_adjusted_effort_is_sent() {
    let mut replay = Replay::ready(
        "effort",
        codec(new_conversation(), Some("gpt-5.5"), Some(Effort::Max)),
    );

    replay.submit(&submission(5), "Say hi").expect("ready");

    assert_eq!(replay.seen.written, replay.recorded("turn/start"));
    assert_eq!(replay.seen.written[0]["params"]["effort"], "xhigh");
}

#[test]
fn a_401_is_an_authentication_retry() {
    let mut replay = Replay::ready("unauth", codec(new_conversation(), None, None));
    replay.submit(&submission(4), "Say hi").expect("ready");

    replay.feed_until(is_turn_end);

    let first_retry = replay
        .seen
        .events
        .iter()
        .find(|event| matches!(event, CodecEvent::Retrying { .. }));
    assert_eq!(
        first_retry,
        Some(&CodecEvent::Retrying {
            cause: RetryCause::Authentication
        })
    );
    let failure = replay.turn_end().failure.map(|failure| failure.kind);
    assert_eq!(failure, Some(FailureKind::AuthenticationFailed));
}

#[test]
fn a_provider_mismatch_on_turn_start_fails_the_run() {
    let mut replay = Replay::ready("start-new", codec(new_conversation(), None, None));
    replay.submit(&submission(4), "Say hi").expect("ready");
    let turn = replay.seen.written[0]["id"].clone();
    let refusal = json!({
        "id": turn,
        "error": {
            "code": -32600,
            "data": {"type": "modelProviderMismatch", "modelProvider": "openai", "currentModelProvider": "mock"},
            "message": "This chat uses openai, but your current provider is mock.",
        },
    });
    let mut io = CodecIo::default();

    replay
        .codec
        .receive(refusal.to_string().as_bytes(), &mut io)
        .expect("a line Codex writes");

    let events = io.take_events();
    assert_eq!(
        events,
        vec![CodecEvent::HarnessFailed(HarnessFailure {
            kind: FailureKind::ProviderMismatch,
            message: "This chat uses openai, but your current provider is mock.".to_owned(),
        })]
    );
}
