//! Messages given with `steer` during a run: `turn/steer` into the running turn once it has its
//! ID, `turn/start` while none runs, and a steer Codex refused as too late for its turn.

use super::*;

/// The ID Codex gives the prompt's turn in these tests.
const TURN: &str = "turn-1";

/// The ID Codex gives a message's turn.
const NEXT_TURN: &str = "turn-2";

/// The schema the run's answer must match.
fn schema() -> Value {
    json!({"type": "object", "properties": {"n": {"type": "integer"}}})
}

/// A run on the `effort` transcript, which sends the effort `xhigh`, with an output schema.
fn ready() -> Replay {
    Replay::ready(
        "effort",
        CodexCodec::new(CodecStart {
            model: Some("gpt-5.5".to_owned()),
            effort: Some(Effort::Max),
            output_schema: Some(schema()),
            ..CodecStart::new(new_conversation(), PermissionMode::Auto)
        }),
    )
}

fn thread(replay: &Replay) -> String {
    thread_id(&replay.lines)
}

/// The ID of the codec's last request.
fn last_request(replay: &Replay) -> Value {
    replay.seen.written.last().expect("a request was written")["id"].clone()
}

/// A run whose prompt `submission(4)` started the turn `TURN`.
fn running() -> Replay {
    let mut replay = ready();
    replay.submit(&submission(4), "Say hi").expect("ready");
    let id = last_request(&replay);
    replay.receive(&json!({"id": id, "result": {"turn": {"id": TURN}}}));
    replay.seen = Seen::default();
    replay
}

#[test]
fn a_message_waits_for_the_turn_s_id() {
    let mut replay = ready();
    replay.submit(&submission(4), "Say hi").expect("ready");
    assert!(
        !replay.codec.can_steer(),
        "not while turn/start has not answered"
    );
    assert_eq!(
        replay.steer(&submission(5), "Use v2."),
        Err(CodecError::OutOfOrder),
        "a message waits for the turn's ID"
    );
    let id = last_request(&replay);
    replay.receive(&json!({"id": id, "result": {"turn": {"id": TURN}}}));
    assert!(replay.codec.can_steer(), "once the turn has its ID");
}

fn completed(replay: &Replay, turn: &str, status: &str) -> Value {
    json!({"method": "turn/completed", "params": {"threadId": thread(replay), "turn": {"id": turn, "items": [], "status": status, "error": null}}})
}

fn refusal(id: &Value, message: &str) -> Value {
    json!({"id": id, "error": {"code": -32600, "message": message}})
}

/// The `turn/start` of the message `submission(5)` that the codec wrote last.
fn message_turn_start(replay: &Replay) -> Value {
    json!({
        "id": last_request(replay),
        "method": "turn/start",
        "params": {
            "threadId": thread(replay),
            "input": [{"type": "text", "text": "Use v2.", "text_elements": []}],
            "clientUserMessageId": submission(5).as_uuid(),
            "effort": "xhigh",
            "outputSchema": schema(),
        },
    })
}

fn ends(replay: &Replay) -> Vec<(Option<SubmissionId>, Outcome)> {
    replay
        .seen
        .events
        .iter()
        .filter_map(|event| match event {
            CodecEvent::TurnEnded(end) => Some((end.submission, end.outcome)),
            _ => None,
        })
        .collect()
}

#[test]
fn messages_wait_for_the_handshake() {
    let mut codec = CodexCodec::new(CodecStart::new(new_conversation(), PermissionMode::Auto));
    codec.start(&mut CodecIo::default());
    assert!(!codec.can_steer(), "not during the handshake");
    assert!(ready().codec.can_steer(), "once ready, with no turn");
}

#[test]
fn a_message_during_a_turn_is_a_steer_and_read() {
    let mut replay = running();
    let message = submission(5);
    replay
        .steer(&message, "Use v2.")
        .expect("a turn with an ID runs");
    let id = last_request(&replay);
    assert_eq!(
        replay.seen.written,
        [json!({
            "id": id,
            "method": "turn/steer",
            "params": {
                "threadId": thread(&replay),
                "input": [{"type": "text", "text": "Use v2.", "text_elements": []}],
                "clientUserMessageId": message.as_uuid(),
                "expectedTurnId": TURN,
            },
        })],
        "the steer"
    );
    replay.receive(&json!({"id": id, "result": {"turnId": TURN}}));
    assert_eq!(
        replay.seen.events,
        [CodecEvent::Accepted {
            submission: message
        }],
        "queued for the running turn, not yet read"
    );
    replay.seen = Seen::default();
    replay.receive(&message_item(&replay, &message));
    assert_eq!(replay.seen.events, [], "recorded, not yet read");
    replay.receive(&model_item(&replay));
    assert_eq!(
        replay.seen.events.first(),
        Some(&CodecEvent::Read {
            submission: message
        }),
        "read once the model went on after the message's item: {:?}",
        replay.seen.events
    );
}

/// The `item/completed` of an agent message of the turn, the model's next item.
fn model_item(replay: &Replay) -> Value {
    json!({"method": "item/completed", "params": {"threadId": thread(replay), "turnId": TURN, "item": {"type": "agentMessage", "id": "msg-2", "text": "On it."}}})
}

#[test]
fn a_model_item_that_starts_after_the_message_s_item_reads_it() {
    let mut replay = taken();
    let message = submission(5);
    replay.receive(&message_item(&replay, &message));
    replay.receive(&json!({"method": "item/started", "params": {"threadId": thread(&replay), "turnId": TURN, "item": {"type": "reasoning", "id": "rs-2", "summary": [], "content": []}}}));
    assert_eq!(
        replay.seen.events,
        [CodecEvent::Read {
            submission: message
        }],
        "read as the model's next item starts, before it completes"
    );
}

#[test]
fn a_model_item_before_the_message_s_item_leaves_it_waiting() {
    let mut replay = taken();
    let message = submission(5);
    replay.receive(&model_item(&replay));
    replay.receive(&message_item(&replay, &message));
    replay.receive(&model_item(&replay));
    replay.receive(&completed(&replay, TURN, "completed"));
    let settled: Vec<&CodecEvent> = replay
        .seen
        .events
        .iter()
        .filter(|event| matches!(event, CodecEvent::Read { .. } | CodecEvent::Unread { .. }))
        .collect();
    assert_eq!(
        settled,
        [&CodecEvent::Read {
            submission: message
        }],
        "read once, by the model item after its own"
    );
}

#[test]
fn a_message_recorded_before_codex_answered_the_steer_is_read() {
    let mut replay = running();
    let message = submission(5);
    replay.steer(&message, "Use v2.").expect("a turn runs");
    let id = last_request(&replay);
    replay.receive(&message_item(&replay, &message));
    replay.receive(&json!({"id": id, "result": {"turnId": TURN}}));
    replay.receive(&model_item(&replay));
    let read = CodecEvent::Read {
        submission: message,
    };
    assert!(
        replay.seen.events.contains(&read),
        "the item before the answer counts: {:?}",
        replay.seen.events
    );
}

#[test]
fn a_steer_answered_after_its_turn_completed_leaves_nothing_waiting() {
    let mut replay = running();
    let message = submission(5);
    replay.steer(&message, "Use v2.").expect("a turn runs");
    let id = last_request(&replay);
    replay.receive(&message_item(&replay, &message));
    replay.receive(&completed(&replay, TURN, "completed"));
    replay.seen = Seen::default();
    replay.receive(&json!({"id": id, "result": {"turnId": TURN}}));
    assert_eq!(
        replay.seen.events,
        [
            CodecEvent::Accepted {
                submission: message
            },
            CodecEvent::Read {
                submission: message
            },
        ],
        "the completed turn read the message it recorded"
    );
    assert!(replay.codec.can_steer(), "nothing of the message waits");
}

#[test]
fn a_message_recorded_as_a_failed_turn_finishes_is_left_to_the_run() {
    let mut replay = taken();
    replay.receive(&message_item(&replay, &submission(5)));
    replay.receive(&completed(&replay, TURN, "failed"));
    assert!(
        !replay
            .seen
            .events
            .iter()
            .any(|event| matches!(event, CodecEvent::Read { .. } | CodecEvent::Unread { .. })),
        "the model never went on after it: {:?}",
        replay.seen.events
    );
}

/// The `item/completed` of the user message the turn recorded for `message`.
fn message_item(replay: &Replay, message: &SubmissionId) -> Value {
    json!({"method": "item/completed", "params": {"threadId": thread(replay), "turnId": TURN, "item": {"type": "userMessage", "id": "user-2", "clientId": message.as_uuid()}}})
}

/// A running turn whose message Codex took, without recording its item yet.
fn taken() -> Replay {
    let mut replay = running();
    replay
        .steer(&submission(5), "Use v2.")
        .expect("a turn runs");
    let id = last_request(&replay);
    replay.receive(&json!({"id": id, "result": {"turnId": TURN}}));
    replay.seen = Seen::default();
    replay
}

#[test]
fn a_taken_message_a_completed_turn_did_not_read_is_unread() {
    let mut replay = taken();
    replay.receive(&completed(&replay, TURN, "completed"));
    let unread = CodecEvent::Unread {
        submission: submission(5),
    };
    assert_eq!(
        replay.seen.events.first(),
        Some(&unread),
        "unread before the turn's end: {:?}",
        replay.seen.events
    );
}

#[test]
fn a_taken_message_a_failed_turn_did_not_read_is_left_to_the_run() {
    let mut replay = taken();
    replay.receive(&completed(&replay, TURN, "failed"));
    assert!(
        !replay.seen.events.iter().any(|event| matches!(
            event,
            CodecEvent::Read { .. } | CodecEvent::Unread { .. } | CodecEvent::Rejected { .. }
        )),
        "neither read nor refused: {:?}",
        replay.seen.events
    );
}

#[test]
fn a_message_while_no_turn_runs_starts_one() {
    let mut replay = running();
    replay.receive(&completed(&replay, TURN, "completed"));
    let message = submission(5);
    replay.steer(&message, "Use v2.").expect("no turn runs");
    assert_eq!(
        replay.seen.written,
        [message_turn_start(&replay)],
        "a turn/start with the run's effort and schema"
    );
    let id = last_request(&replay);
    replay.receive(&json!({"id": id, "result": {"turn": {"id": NEXT_TURN}}}));
    replay.receive(&completed(&replay, NEXT_TURN, "completed"));
    assert_eq!(
        ends(&replay),
        [
            (Some(submission(4)), Outcome::Completed),
            (Some(message), Outcome::Completed)
        ],
        "{:?}",
        replay.seen.events
    );
    assert!(
        replay.seen.events.contains(&CodecEvent::Accepted {
            submission: message
        }),
        "accepted on the turn/start answer: {:?}",
        replay.seen.events
    );
}

/// A running turn whose message's `turn/steer` was written, and the ID of that request.
fn steered() -> (Replay, Value) {
    let mut replay = running();
    replay
        .steer(&submission(5), "Use v2.")
        .expect("a turn runs");
    let steer = last_request(&replay);
    replay.seen = Seen::default();
    (replay, steer)
}

/// The owners of the turns that end once the message's `turn/start` answered and its turn
/// completed.
fn after_the_message_turn(replay: &mut Replay) -> Vec<Option<SubmissionId>> {
    let id = last_request(replay);
    replay.receive(&json!({"id": id, "result": {"turn": {"id": NEXT_TURN}}}));
    replay.receive(&completed(replay, NEXT_TURN, "completed"));
    ends(replay).into_iter().map(|(owner, _)| owner).collect()
}

#[test]
fn a_steer_refused_after_its_turn_completed_starts_the_next_turn() {
    let (mut replay, steer) = steered();
    replay.receive(&completed(&replay, TURN, "completed"));
    replay.receive(&refusal(&steer, "no active turn to steer"));
    assert_eq!(
        replay.seen.written,
        [message_turn_start(&replay)],
        "one turn/start at once"
    );
    assert_eq!(
        after_the_message_turn(&mut replay),
        [Some(submission(4)), Some(submission(5))],
        "{:?}",
        replay.seen.events
    );
}

#[test]
fn a_steer_refused_before_its_turn_completed_waits_for_the_end() {
    let rows = [
        ("no active turn", "no active turn to steer"),
        (
            "another turn",
            "expected active turn id 'turn-1' but found 'turn-0'",
        ),
    ];
    for (name, refused) in rows {
        let (mut replay, steer) = steered();
        replay.receive(&refusal(&steer, refused));
        assert!(
            replay.seen.written.is_empty(),
            "{name}: held: {:?}",
            replay.seen.written
        );
        replay.receive(&completed(&replay, TURN, "completed"));
        assert_eq!(
            replay.seen.written,
            [message_turn_start(&replay)],
            "{name}: one turn/start"
        );
        assert_eq!(
            after_the_message_turn(&mut replay),
            [Some(submission(4)), Some(submission(5))],
            "{name}: {:?}",
            replay.seen.events
        );
    }
}

/// The refusals and turn ends among `replay`'s events, in order.
fn refusals_and_ends(replay: &Replay) -> Vec<&CodecEvent> {
    replay
        .seen
        .events
        .iter()
        .filter(|event| {
            matches!(
                event,
                CodecEvent::Rejected { .. } | CodecEvent::TurnEnded(_)
            )
        })
        .collect()
}

/// The refusal of the message whose turn ended as failed before Codex took it.
fn refused_after_a_failure() -> CodecEvent {
    CodecEvent::Rejected {
        submission: submission(5),
        reason: "the turn ended as failed before Codex took the message".to_owned(),
    }
}

#[test]
fn a_steer_refused_before_its_turn_failed_is_rejected_before_the_end() {
    let (mut replay, steer) = steered();
    replay.receive(&refusal(&steer, "no active turn to steer"));
    replay.receive(&completed(&replay, TURN, "failed"));
    assert!(
        replay.seen.written.is_empty(),
        "no turn/start: {:?}",
        replay.seen.written
    );
    let events = refusals_and_ends(&replay);
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(
        events[0],
        &refused_after_a_failure(),
        "rejected before the turn's end: {events:?}"
    );
    assert!(
        !replay
            .seen
            .events
            .iter()
            .any(|event| matches!(event, CodecEvent::Unread { .. })),
        "never unread: {:?}",
        replay.seen.events
    );
}

#[test]
fn a_steer_refused_after_its_turn_failed_is_rejected() {
    let (mut replay, steer) = steered();
    replay.receive(&completed(&replay, TURN, "failed"));
    replay.receive(&refusal(&steer, "no active turn to steer"));
    assert!(
        replay.seen.written.is_empty(),
        "no turn/start: {:?}",
        replay.seen.written
    );
    let events = refusals_and_ends(&replay);
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(events[1], &refused_after_a_failure(), "{events:?}");
}

#[test]
fn another_refusal_of_a_steer_is_rejected() {
    let mut replay = running();
    replay
        .steer(&submission(5), "Use v2.")
        .expect("a turn runs");
    let steer = last_request(&replay);
    replay.seen = Seen::default();
    replay.receive(&refusal(&steer, "input is too large"));
    assert_eq!(
        replay.seen.events,
        [CodecEvent::Rejected {
            submission: submission(5),
            reason: "input is too large".to_owned(),
        }],
        "Codex's message"
    );
    assert!(replay.codec.can_steer(), "the next message can follow");
}
