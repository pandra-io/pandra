//! Messages given with `steer` during a run: `prompt` with `streamingBehavior: "steer"`, read when
//! the text Pi queued leaves its steering queue, a turn of its own when Pi starts one, and unread
//! when Pi settles with it still queued.

use super::*;

/// The message's submission.
fn message() -> SubmissionId {
    SubmissionId::from_random_bytes([9; 16])
}

/// A ready codec whose prompt [`submission`] started a turn.
fn running() -> PiCodec {
    let mut codec = started();
    codec
        .submit(&submission(), "Hi", &mut CodecIo::default())
        .expect("ready");
    feed(&mut codec, &answer(&submission(), "started")).expect("read");
    codec
}

fn answer(id: &SubmissionId, disposition: &str) -> Value {
    json!({"type": "response", "id": id.as_uuid(), "command": "prompt", "success": true, "data": {"disposition": disposition}})
}

fn queue(steering: &[&str], follow_up: &[&str]) -> Value {
    json!({"type": "queue_update", "steering": steering, "followUp": follow_up})
}

fn settled() -> Value {
    json!({"type": "agent_settled", "aborted": false})
}

fn aborted() -> Value {
    json!({"type": "agent_settled", "aborted": true})
}

/// Steers `text` as [`message`], returning the lines the codec wrote.
fn steer(codec: &mut PiCodec, text: &str) -> Vec<Value> {
    let mut io = CodecIo::default();
    codec
        .steer(&message(), text, Voice::Agent, &mut io)
        .expect("a message can be written");
    io.take_lines().iter().map(|line| parse(line)).collect()
}

/// The submissions of the turns `events` end, in order.
fn ends(events: &[CodecEvent]) -> Vec<Option<SubmissionId>> {
    events
        .iter()
        .filter_map(|event| match event {
            CodecEvent::TurnEnded(end) => Some(end.submission),
            _ => None,
        })
        .collect()
}

#[test]
fn a_message_is_a_steering_prompt() {
    let mut codec = started();
    let mut io = CodecIo::default();
    codec.submit(&submission(), "Hi", &mut io).expect("ready");
    assert_eq!(
        io.take_lines()
            .iter()
            .map(|line| parse(line))
            .collect::<Vec<_>>(),
        [json!({"type": "prompt", "id": submission().as_uuid(), "message": "Hi"})],
        "a prompt has no streaming behavior"
    );
    assert!(
        !codec.can_steer(),
        "not before Pi started the prompt's run, which a message could overtake"
    );
    feed(&mut codec, &answer(&submission(), "started")).expect("read");
    assert!(codec.can_steer(), "once Pi started the prompt's run");
    assert_eq!(
        steer(&mut codec, "Use v2."),
        [
            json!({"type": "prompt", "id": message().as_uuid(), "message": "Use v2.", "streamingBehavior": "steer"})
        ],
        "a message steers"
    );
}

#[test]
fn a_queued_message_is_read_when_its_queued_text_leaves_the_queue() {
    let mut codec = running();
    steer(&mut codec, "Use v2.");
    assert!(!codec.can_steer(), "not while Pi has not answered");
    assert_eq!(
        feed(&mut codec, &queue(&["Use v2."], &[])).expect("read"),
        [],
        "queued, not yet answered"
    );
    assert_eq!(
        feed(&mut codec, &answer(&message(), "queued")).expect("read"),
        [CodecEvent::Accepted {
            submission: message()
        }],
        "queued is accepted"
    );
    assert!(!codec.can_steer(), "not while ours waits in Pi's queue");
    assert_eq!(
        feed(&mut codec, &queue(&[], &[])).expect("read"),
        [CodecEvent::Read {
            submission: message()
        }],
        "delivered"
    );
    assert!(codec.can_steer(), "once Pi delivered it");
    let events = feed(&mut codec, &settled()).expect("read");
    assert_eq!(ends(&events), [Some(submission())], "{events:?}");
}

#[test]
fn a_rewritten_message_is_followed_by_the_text_pi_queued() {
    let mut codec = running();
    steer(&mut codec, "Use v2.");
    feed(&mut codec, &queue(&["USE V2."], &[])).expect("read");
    feed(&mut codec, &answer(&message(), "queued")).expect("read");
    assert_eq!(
        feed(&mut codec, &queue(&["USE V2.", "Use v2."], &[])).expect("read"),
        [],
        "another's entry with the text sent changes nothing"
    );
    assert_eq!(
        feed(&mut codec, &queue(&["Use v2."], &[])).expect("read"),
        [CodecEvent::Read {
            submission: message()
        }],
        "the rewritten text left the queue"
    );
}

#[test]
fn a_started_message_owns_the_next_turn() {
    let mut codec = running();
    let events = feed(&mut codec, &settled()).expect("read");
    assert_eq!(ends(&events), [Some(submission())], "{events:?}");
    steer(&mut codec, "Use v2.");
    assert_eq!(
        feed(&mut codec, &answer(&message(), "started")).expect("read"),
        [CodecEvent::Accepted {
            submission: message()
        }],
        "started is accepted"
    );
    assert!(
        codec.can_steer(),
        "a next message may steer the message's turn"
    );
    let events = feed(&mut codec, &settled()).expect("read");
    assert_eq!(ends(&events), [Some(message())], "{events:?}");
}

/// Pi's refusals of the message: the `handled` disposition, and a failed command, each with the
/// reason the message is rejected with.
fn refusals() -> [(&'static str, Value, &'static str); 2] {
    [
        (
            "handled",
            answer(&message(), "handled"),
            "Pi handled the prompt without starting a turn",
        ),
        (
            "failed",
            json!({"type": "response", "id": message().as_uuid(), "command": "prompt", "success": false, "error": "Pi is compacting"}),
            "Pi is compacting",
        ),
    ]
}

#[test]
fn a_refused_message_is_rejected() {
    for (name, response, reason) in refusals() {
        let mut codec = running();
        steer(&mut codec, "Use v2.");
        assert_eq!(
            feed(&mut codec, &response).expect("read"),
            [CodecEvent::Rejected {
                submission: message(),
                reason: reason.to_owned(),
            }],
            "{name}"
        );
    }
}

#[test]
fn a_message_refused_after_the_turn_settled_is_rejected() {
    for (name, response, reason) in refusals() {
        let mut codec = running();
        steer(&mut codec, "Use v2.");
        let events = feed(&mut codec, &settled()).expect("read");
        assert_eq!(ends(&events), [Some(submission())], "{name}: {events:?}");
        assert_eq!(
            feed(&mut codec, &response).expect("read"),
            [CodecEvent::Rejected {
                submission: message(),
                reason: reason.to_owned(),
            }],
            "{name}"
        );
    }
}

#[test]
fn a_message_still_queued_at_the_settle_is_unread() {
    for (name, settle) in [("settled", settled()), ("aborted", aborted())] {
        let mut codec = running();
        steer(&mut codec, "Use v2.");
        feed(
            &mut codec,
            &queue(&["Someone else's steer", "Use v2."], &["later"]),
        )
        .expect("read");
        feed(&mut codec, &answer(&message(), "queued")).expect("read");
        let mut io = CodecIo::default();
        let line = serde_json::to_vec(&settle).expect("JSON");
        codec.receive(&line, &mut io).expect("read");
        let events = io.take_events();
        assert_eq!(
            events.first(),
            Some(&CodecEvent::Unread {
                submission: message()
            }),
            "unread before the turn's end, {name}: {events:?}"
        );
        assert_eq!(ends(&events), [Some(submission())], "{name}");
        assert!(
            io.take_lines().is_empty(),
            "nothing is written to Pi, {name}"
        );
        assert!(codec.can_steer(), "once Pi settled, {name}");
    }
}
