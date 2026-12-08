//! Messages given with `steer` during a run: the line written, when the agent read one in the
//! running turn, and when one owns a turn of its own.

use super::*;

/// The prompt and the message the 2.1.327 next-turn transcripts were recorded with.
const PROMPT: &str = "5a5a5a5a-0000-4000-8000-000000000011";
const MESSAGE: &str = "5a5a5a5a-0000-4000-8000-000000000012";

/// A prompt UUID that no transcript sent.
const FOREIGN: &str = "5a5a5a5a-0000-4000-8000-000000000009";

/// The 2.1.327 transcript in which the message is regular, and the one in which it is synthetic.
const NEXT_TURN: [&str; 2] = ["message-next-turn", "message-next-turn-synthetic"];

fn next_turn(name: &str) -> Vec<Recorded> {
    transcript_of("2.1.327", name)
}

/// A codec that is ready, as the 2.1.327 transcripts' `initialize` answer makes it.
fn ready() -> ClaudeCodec {
    let mut codec = codec(MOCK_01_SESSION);
    replay(&mut codec, &next_turn(NEXT_TURN[0])[..2], &[]);
    codec
}

/// A ready codec that wrote the prompt `PROMPT` and read its `started`.
fn running() -> ClaudeCodec {
    let mut codec = ready();
    codec
        .submit(&submission(PROMPT), "PROBE_SLOW", &mut CodecIo::default())
        .expect("a prompt can be written");
    receive(&mut codec, &lifecycle(PROMPT, "started"));
    codec
}

fn steer(codec: &mut ClaudeCodec, id: &str, voice: Voice) -> Vec<String> {
    let mut io = CodecIo::default();
    codec
        .steer(&submission(id), "Use v2.", voice, &mut io)
        .expect("a message can be written");
    io.take_lines()
        .into_iter()
        .map(|line| String::from_utf8(line).expect("UTF-8"))
        .collect()
}

fn lifecycle(id: &str, state: &str) -> String {
    json!({"type": "command_lifecycle", "command_uuid": id, "state": state, "uuid": "00000000-0000-4000-8000-000000000000", "session_id": MOCK_01_SESSION}).to_string()
}

/// The first `result` of the next-turn transcript, naming `uuid` and listing `uuids`.
fn result(uuid: Option<&str>, uuids: Option<&[&str]>) -> String {
    let lines = next_turn(NEXT_TURN[0]);
    edited(
        &find_out(&lines, |message| message["type"] == "result"),
        |message| {
            message["user_message_uuid"] = json!(uuid);
            message["user_message_uuids"] = json!(uuids);
        },
    )
}

fn ends(events: &[CodecEvent]) -> Vec<Option<SubmissionId>> {
    turn_ends(events).iter().map(|end| end.submission).collect()
}

#[test]
fn a_message_is_a_user_line_marked_only_for_an_agent() {
    let codec = codec(MOCK_01_SESSION);
    assert!(!codec.can_steer(), "not before the harness is ready");
    let mut codec = ready();
    assert!(codec.can_steer(), "once the harness is ready");
    assert_eq!(
        steer(&mut codec, MESSAGE, Voice::User),
        [format!(
            r#"{{"type":"user","message":{{"role":"user","content":"Use v2."}},"parent_tool_use_id":null,"uuid":"{MESSAGE}","client_composed":true}}"#
        )],
        "the user's message"
    );
    assert_eq!(
        steer(&mut codec, FOREIGN, Voice::Agent),
        [format!(
            r#"{{"type":"user","message":{{"role":"user","content":"Use v2."}},"parent_tool_use_id":null,"uuid":"{FOREIGN}","client_composed":true,"isSynthetic":true}}"#
        )],
        "an agent's message"
    );
}

#[test]
fn a_message_started_in_a_running_turn_was_read() {
    let mut codec = running();
    steer(&mut codec, MESSAGE, Voice::User);
    let message = submission(MESSAGE);
    assert_eq!(
        receive(&mut codec, &lifecycle(MESSAGE, "queued")),
        [CodecEvent::Accepted {
            submission: message
        }],
        "queued"
    );
    assert_eq!(
        receive(&mut codec, &lifecycle(MESSAGE, "started")),
        [CodecEvent::Read {
            submission: message
        }],
        "started while the prompt's turn runs"
    );
    let events = receive(&mut codec, &result(Some(PROMPT), Some(&[PROMPT])));
    assert_eq!(ends(&events), [Some(submission(PROMPT))], "{events:?}");
    let events = receive(&mut codec, &result(None, None));
    assert_eq!(
        ends(&events),
        [],
        "nothing of ours waits, so an unnamed result is another's: {events:?}"
    );
}

#[test]
fn a_foreign_result_does_not_end_the_active_turn() {
    let mut codec = running();
    steer(&mut codec, MESSAGE, Voice::User);
    receive(&mut codec, &lifecycle(MESSAGE, "queued"));
    // Either field names the prompts a result is for.
    for foreign in [
        result(Some(FOREIGN), Some(&[FOREIGN])),
        result(Some(FOREIGN), None),
        result(None, Some(&[FOREIGN])),
    ] {
        let events = receive(&mut codec, &foreign);
        assert_eq!(ends(&events), [], "{foreign}: {events:?}");
    }
    let events = receive(&mut codec, &result(Some(PROMPT), Some(&[PROMPT])));
    assert_eq!(ends(&events), [Some(submission(PROMPT))], "{events:?}");
}

/// A `started` repeated for the submission whose turn runs changes nothing: nothing is read,
/// and the submission's result still ends its turn.
#[test]
fn a_repeated_started_of_the_running_turn_changes_nothing() {
    let message_s_turn = || {
        let mut codec = running();
        steer(&mut codec, MESSAGE, Voice::User);
        receive(&mut codec, &lifecycle(MESSAGE, "queued"));
        receive(&mut codec, &result(Some(PROMPT), Some(&[PROMPT])));
        receive(&mut codec, &lifecycle(MESSAGE, "started"));
        codec
    };
    for (name, mut codec, id) in [
        ("the prompt's", running(), PROMPT),
        ("a message's", message_s_turn(), MESSAGE),
    ] {
        let again = receive(&mut codec, &lifecycle(id, "started"));
        let events = receive(&mut codec, &result(Some(id), Some(&[id])));

        assert_eq!(again, [], "{name}");
        assert_eq!(ends(&events), [Some(submission(id))], "{name}: {events:?}");
    }
}

#[test]
fn a_listed_message_was_read() {
    let mut codec = running();
    steer(&mut codec, MESSAGE, Voice::User);
    receive(&mut codec, &lifecycle(MESSAGE, "queued"));
    let events = receive(&mut codec, &result(Some(PROMPT), Some(&[PROMPT, MESSAGE])));
    let read = CodecEvent::Read {
        submission: submission(MESSAGE),
    };
    let read_at = events.iter().position(|event| *event == read);
    let ended_at = events
        .iter()
        .position(|event| matches!(event, CodecEvent::TurnEnded(_)));
    assert!(
        read_at.is_some() && read_at < ended_at,
        "Read before the turn's end: {events:?}"
    );
    assert_eq!(ends(&events), [Some(submission(PROMPT))], "{events:?}");
}

#[test]
fn a_message_queued_past_the_result_owns_the_next_turn() {
    for name in NEXT_TURN {
        let lines = next_turn(name);
        let (prompt, message) = (submission(PROMPT), submission(MESSAGE));
        let replay = replay_steering(
            &mut codec(MOCK_01_SESSION),
            &lines,
            &[prompt, message],
            &[message],
        );
        let ends: Vec<_> = replay
            .turn_ends()
            .iter()
            .map(|end| (end.submission, end.answer.clone()))
            .collect();
        assert_eq!(
            ends,
            [
                (Some(prompt), Some("0 1 2 3 4 5 6 7 8 9 ".to_owned())),
                (Some(message), Some("OK".to_owned())),
            ],
            "{name}"
        );
        assert!(
            !replay
                .events
                .iter()
                .any(|event| matches!(event, CodecEvent::Read { .. })),
            "a message that owns a turn is never read: {:?}",
            replay.events
        );
        let accepted = CodecEvent::Accepted {
            submission: message,
        };
        assert!(replay.events.contains(&accepted), "{name}");
        let recorded: Vec<Value> = lines
            .iter()
            .filter(|line| line.dir == Dir::In && line.json().is_some_and(|m| m["type"] == "user"))
            .filter_map(Recorded::json)
            .collect();
        let written: Vec<&Value> = replay
            .written
            .iter()
            .filter(|line| line["type"] == "user")
            .collect();
        assert_eq!(
            written,
            recorded.iter().collect::<Vec<_>>(),
            "the lines the probe sent: {name}"
        );
    }
}

#[test]
fn an_unnamed_result_ends_the_turn_a_message_started() {
    let mut codec = running();
    steer(&mut codec, MESSAGE, Voice::User);
    receive(&mut codec, &lifecycle(MESSAGE, "queued"));
    let events = receive(&mut codec, &result(Some(PROMPT), Some(&[PROMPT])));
    assert_eq!(ends(&events), [Some(submission(PROMPT))], "{events:?}");
    receive(&mut codec, &lifecycle(MESSAGE, "started"));
    let events = receive(&mut codec, &result(None, None));
    assert_eq!(
        ends(&events),
        [Some(submission(MESSAGE))],
        "the active message's turn: {events:?}"
    );
}

mod during_a_turn_of_its_own {
    //! A message written while Claude Code is in a turn it took by itself, as during the wait for
    //! its background work: the agent reads it in that turn, which stays Claude Code's own.

    use pandra_harness::BackgroundWork;

    use super::*;

    /// The conversation and the prompt of the 2.1.327 background transcripts.
    const SESSION: &str = "11111111-2222-4333-8444-555555555555";
    const PROMPT: &str = "11111111-1111-4111-8111-111111111111";

    /// The background command's run: its list, the prompt's result, the follow-up's
    /// `system/init`, and the follow-up's result.
    fn bash() -> [String; 4] {
        let lines = transcript_of("2.1.327", "background-bash");
        [
            find_out(&lines, |m| {
                m["subtype"] == "background_tasks_changed" && m["tasks"][0].is_object()
            }),
            find_out(&lines, |m| m["type"] == "result" && m["origin"].is_null()),
            find_out(&lines, |m| m["subtype"] == "init"),
            find_out(&lines, |m| m["type"] == "result" && m["origin"].is_object()),
        ]
    }

    /// A ready codec whose prompt's turn ended while the background command runs.
    fn waiting() -> ClaudeCodec {
        let mut codec = codec(SESSION);
        replay(&mut codec, &next_turn(NEXT_TURN[0])[..2], &[]);
        codec
            .submit(&submission(PROMPT), "Reply", &mut CodecIo::default())
            .expect("a prompt can be written");
        let [list, result, ..] = bash();
        receive(&mut codec, &list);
        receive(&mut codec, &result);
        codec
    }

    /// Whether `events` end a turn of Claude Code's own and leave none running.
    fn ends_its_own_turn(events: &[CodecEvent]) -> bool {
        events
            .iter()
            .any(|event| matches!(event, CodecEvent::FollowUpEnded(_)))
            && events.iter().any(|event| {
                matches!(
                    event,
                    CodecEvent::Background(BackgroundWork { in_turn: false, .. })
                )
            })
            && !events
                .iter()
                .any(|event| matches!(event, CodecEvent::TurnEnded(_)))
    }

    #[test]
    fn a_marked_message_started_in_it_was_read() {
        let mut codec = waiting();
        let [_, _, init, follow_up] = bash();
        receive(&mut codec, &init);
        steer(&mut codec, MESSAGE, Voice::Agent);
        receive(&mut codec, &lifecycle(MESSAGE, "queued"));

        let started = receive(&mut codec, &lifecycle(MESSAGE, "started"));
        let ended = receive(&mut codec, &follow_up);

        assert_eq!(
            started,
            [CodecEvent::Read {
                submission: submission(MESSAGE)
            }]
        );
        assert!(ends_its_own_turn(&ended), "{ended:?}");
    }

    #[test]
    fn a_message_its_result_lists_was_read() {
        let mut codec = waiting();
        let [_, _, init, follow_up] = bash();
        receive(&mut codec, &init);
        steer(&mut codec, MESSAGE, Voice::User);
        // Without its origin, only the message it lists ties the result to the turn.
        let follow_up = edited(&follow_up, |message| {
            message["origin"] = json!(null);
            message["user_message_uuid"] = json!(MESSAGE);
            message["user_message_uuids"] = json!([MESSAGE]);
        });

        let ended = receive(&mut codec, &follow_up);

        assert!(
            ended.contains(&CodecEvent::Read {
                submission: submission(MESSAGE)
            }),
            "{ended:?}"
        );
        assert!(ends_its_own_turn(&ended), "{ended:?}");
    }

    #[test]
    fn a_message_written_before_its_turn_started_was_read_in_it() {
        let mut codec = waiting();
        let [_, _, init, follow_up] = bash();
        steer(&mut codec, MESSAGE, Voice::Agent);
        receive(&mut codec, &init);
        receive(&mut codec, &lifecycle(MESSAGE, "queued"));

        let started = receive(&mut codec, &lifecycle(MESSAGE, "started"));
        let ended = receive(&mut codec, &follow_up);

        assert_eq!(
            started,
            [CodecEvent::Read {
                submission: submission(MESSAGE)
            }]
        );
        assert!(ends_its_own_turn(&ended), "{ended:?}");
    }

    #[test]
    fn a_foreign_result_does_not_end_it() {
        let mut codec = waiting();
        let [_, _, init, follow_up] = bash();
        receive(&mut codec, &init);
        // Without an origin, and with the one Claude Code gives a synthetic message's result.
        for origin in [json!(null), json!({"kind": "unclassified"})] {
            let foreign = edited(&follow_up, |message| {
                message["origin"] = origin.clone();
                message["user_message_uuid"] = json!(FOREIGN);
                message["user_message_uuids"] = json!([FOREIGN]);
            });

            let ignored = receive(&mut codec, &foreign);

            assert!(
                !ignored
                    .iter()
                    .any(|event| matches!(event, CodecEvent::FollowUpEnded(_))),
                "{origin}: {ignored:?}"
            );
        }
        let ended = receive(&mut codec, &follow_up);
        assert!(ends_its_own_turn(&ended), "{ended:?}");
    }

    /// A subagent's hand-back gives Claude Code a turn of its own whose result names nothing and
    /// comes from no task notification (`origin.kind` `peer`, as 2.1.327 writes it): it ends that
    /// turn, and a message written during it and not yet started keeps waiting for its own.
    #[test]
    fn a_hand_back_s_result_ends_it_while_a_message_waits() {
        let mut codec = waiting();
        let [_, _, init, follow_up] = bash();
        receive(&mut codec, &init);
        steer(&mut codec, MESSAGE, Voice::User);
        receive(&mut codec, &lifecycle(MESSAGE, "queued"));
        let hand_back = edited(&follow_up, |message| {
            message["origin"] = json!({"kind": "peer", "handback": true});
        });

        let ended = receive(&mut codec, &hand_back);

        assert!(ends_its_own_turn(&ended), "{ended:?}");
        receive(&mut codec, &lifecycle(MESSAGE, "started"));
        let message_s = receive(&mut codec, &result(None, None));
        assert_eq!(
            ends(&message_s),
            [Some(submission(MESSAGE))],
            "{message_s:?}"
        );
    }

    #[test]
    fn a_result_listing_a_message_read_in_it_ends_it() {
        let mut codec = waiting();
        let [_, _, init, follow_up] = bash();
        receive(&mut codec, &init);
        steer(&mut codec, MESSAGE, Voice::User);
        receive(&mut codec, &lifecycle(MESSAGE, "queued"));
        receive(&mut codec, &lifecycle(MESSAGE, "started"));
        // Without its origin, only the message it lists, read already, ties it to the turn.
        let follow_up = edited(&follow_up, |message| {
            message["origin"] = json!(null);
            message["user_message_uuid"] = json!(MESSAGE);
            message["user_message_uuids"] = json!([MESSAGE]);
        });

        let ended = receive(&mut codec, &follow_up);

        assert!(ends_its_own_turn(&ended), "{ended:?}");
    }

    #[test]
    fn a_placeholder_before_a_result_listing_a_read_message_leaves_it_tied() {
        let mut codec = waiting();
        let [_, _, init, follow_up] = bash();
        receive(&mut codec, &init);
        steer(&mut codec, MESSAGE, Voice::User);
        receive(&mut codec, &lifecycle(MESSAGE, "queued"));
        receive(&mut codec, &lifecycle(MESSAGE, "started"));
        // Claude Code ends a notification it answered in another turn with an empty result.
        let placeholder = edited(&follow_up, |message| {
            message["result"] = json!("");
            message["num_turns"] = json!(0);
        });
        let follow_up = edited(&follow_up, |message| {
            message["origin"] = json!(null);
            message["user_message_uuid"] = json!(MESSAGE);
            message["user_message_uuids"] = json!([MESSAGE]);
        });

        let skipped = receive(&mut codec, &placeholder);
        let ended = receive(&mut codec, &follow_up);

        assert!(
            !skipped
                .iter()
                .any(|event| matches!(event, CodecEvent::FollowUpEnded(_))),
            "{skipped:?}"
        );
        assert!(ends_its_own_turn(&ended), "{ended:?}");
    }
}
