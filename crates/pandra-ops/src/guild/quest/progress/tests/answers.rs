//! The positions of a quest that asked the user: its waiting step and rounds, its answers, and
//! the attempts that carry a completed quest out again.

use super::*;

/// `plan`, a member's step that asks the user when its status is `questions`, checked by
/// `review`; then `note`.
const ASKS: &str = r#"[[steps]]
name = "plan"
member = "writer"
output-schema = "plan.json"
ask-user = [{ when = { output.status = "questions" } }]

[[steps.checks]]
name = "review"
member = "reviewer"

[[steps]]
name = "note"
member = "writer"
"#;

/// [`ASKS`] without the check.
const ASKS_UNCHECKED: &str = r#"[[steps]]
name = "plan"
member = "writer"
output-schema = "plan.json"
ask-user = [{ when = { output.status = "questions" } }]

[[steps]]
name = "note"
member = "writer"
"#;

fn status(status: &str) -> FinalAnswer {
    data(json!({ "status": status }))
}

fn result(outcome: QuestOutcome) -> QuestEvent {
    QuestEvent::Result(QuestResult {
        quest_id: None,
        outcome,
        exit_code: 0,
        usage: NO_USAGE,
    })
}

fn asked(step: &str) -> QuestEvent {
    QuestEvent::AskUser {
        step: step.to_owned(),
    }
}

/// A member's turn `turn` of `step` in the session `byte` that ended with `given`.
fn nth_turn(
    step: &str,
    check_of: Option<&str>,
    turn: u32,
    byte: u8,
    given: FinalAnswer,
) -> Vec<QuestEvent> {
    vec![
        started(step, check_of, turn),
        session(step, byte),
        answer(step, given),
        ended(step, Outcome::Completed, 0),
    ]
}

/// Attempt 1 of [`ASKS`]: `plan`'s turn 1, `review` refuses, the send-back's turn 2 asks, and the
/// quest waits.
fn asked_after_a_send_back() -> Vec<QuestEvent> {
    let mut events = vec![attempt(1)];
    events.extend(nth_turn("plan", None, 1, 2, status("draft")));
    events.extend(nth_turn("review", Some("plan"), 1, 3, data(refuses())));
    events.extend(nth_turn("plan", None, 2, 2, status("questions")));
    events.extend([asked("plan"), result(QuestOutcome::InputRequired)]);
    events
}

/// The check of [`ASKS`] after it refused once in this attempt.
fn refused_once() -> CheckState {
    CheckState {
        session: Some(session_id(3)),
        turns: 1,
        refused: Some(refuses()),
        ran: true,
        round: None,
    }
}

#[test]
fn a_step_that_asked_waits_with_its_rounds() {
    let quest = quest(ASKS);

    let progress = replay(&quest, asked_after_a_send_back()).expect("a position");

    assert_eq!(
        progress.position,
        Position::Waiting {
            index: 0,
            previous: None,
            session: Some(session_id(2)),
            checks: vec![refused_once()],
            rounds: Rounds {
                turns: 2,
                sent_back: 1
            },
        }
    );
    assert_eq!(
        progress.waiting,
        Some(Asked {
            step: "plan".to_owned(),
            turn: 2
        })
    );
    assert_eq!(progress.current, Some(1));
}

#[test]
fn an_answered_step_counts_its_answer_apart() {
    let quest = quest(ASKS);
    let mut events = asked_after_a_send_back();
    events.push(attempt(1));
    events.extend(nth_turn("plan", None, 3, 2, status("questions")));
    events.extend([asked("plan"), result(QuestOutcome::InputRequired)]);

    let progress = replay(&quest, events).expect("a position");

    let Position::Waiting { rounds, checks, .. } = progress.position else {
        panic!("the step waits: {:?}", progress.position);
    };
    assert_eq!(
        rounds,
        Rounds {
            turns: 3,
            sent_back: 1
        }
    );
    assert_eq!(checks, [refused_once()], "the check's turn of this attempt");
    assert_eq!(progress.waiting.map(|asked| asked.turn), Some(3));
}

#[test]
fn a_take_over_that_stopped_leaves_the_quest_waiting() {
    let quest = quest(ASKS);
    let interrupted = QuestEvent::Error(Tagged {
        step: None,
        event: pandra_protocol::ErrorObject {
            code: pandra_protocol::ErrorCode::Interrupted,
            origin: pandra_protocol::Origin::Pandra,
            message: "interrupted".to_owned(),
            issues: Vec::new(),
            details: None,
            remediation: Vec::new(),
        },
    });
    for (row, after) in [
        ("its quest event", vec![attempt(1)]),
        (
            "its quest event, error, and result",
            vec![attempt(1), interrupted, result(QuestOutcome::Interrupted)],
        ),
    ] {
        let mut events = asked_after_a_send_back();
        events.extend(after);

        let position = position(&quest, events);

        assert!(
            matches!(
                position,
                Position::Waiting {
                    rounds: Rounds {
                        turns: 2,
                        sent_back: 1
                    },
                    ..
                }
            ),
            "{row}: {position:?}"
        );
    }
}

/// The checks a position carries.
fn checks_of(position: &Position) -> &[CheckState] {
    match position {
        Position::Continue { checks, .. }
        | Position::Checking { checks, .. }
        | Position::Waiting { checks, .. }
        | Position::Told { checks, .. } => checks,
        Position::Fresh { .. } | Position::Complete { .. } => &[],
    }
}

#[test]
fn a_new_attempt_counts_from_zero() {
    let quest = quest(ASKS);
    let mut cut = vec![attempt(1)];
    cut.extend(nth_turn("plan", None, 1, 2, status("draft")));
    cut.extend(nth_turn("review", Some("plan"), 1, 3, data(refuses())));
    cut.extend([started("plan", None, 2), session("plan", 2)]);
    cut.push(result(QuestOutcome::Interrupted));
    // The next attempt continues the cut turn, which asks.
    let mut asked_next = cut.clone();
    asked_next.push(attempt(2));
    asked_next.extend(nth_turn("plan", None, 1, 2, status("questions")));
    asked_next.extend([asked("plan"), result(QuestOutcome::InputRequired)]);
    for (row, events) in [
        ("an interrupted attempt", cut),
        ("the next attempt waits", asked_next),
    ] {
        let position = position(&quest, events);

        let turns: Vec<u32> = checks_of(&position)
            .iter()
            .map(|check| check.turns)
            .collect();
        assert_eq!(turns, [0], "{row}: {position:?}");
    }
}

#[test]
fn an_output_that_asks_without_its_result_continues_the_turn() {
    for (row, text, checks) in [
        ("with a check", ASKS, vec![CheckState::default()]),
        ("without checks", ASKS_UNCHECKED, Vec::new()),
    ] {
        let quest = quest(text);
        let mut events = vec![attempt(1)];
        events.extend(nth_turn("plan", None, 1, 2, status("questions")));

        let position = position(&quest, events);

        assert_eq!(
            position,
            Position::Continue {
                index: 0,
                previous: None,
                session: session_id(2),
                checks,
            },
            "{row}"
        );
    }
}

#[test]
fn a_missing_ask_user_field_starts_the_step_over() {
    let failed = || {
        let mut events = vec![attempt(1)];
        events.extend(nth_turn("plan", None, 1, 2, data(json!({ "other": 1 }))));
        events.push(result(QuestOutcome::Failed));
        events
    };
    // The next attempt starts the step over and dies before its new session exists.
    let restarted = || {
        let mut events = failed();
        events.extend([attempt(2), started("plan", None, 2)]);
        events
    };
    let rows: [(&str, &str, Vec<QuestEvent>); 4] = [
        ("with a check", ASKS, failed()),
        ("without checks", ASKS_UNCHECKED, failed()),
        ("with a check, restarted", ASKS, restarted()),
        ("without checks, restarted", ASKS_UNCHECKED, restarted()),
    ];
    for (row, text, events) in rows {
        let quest = quest(text);

        let progress = replay(&quest, events).expect(row);

        assert_eq!(
            progress.position,
            Position::Fresh {
                index: 0,
                previous: None
            },
            "{row}"
        );
        assert_eq!(progress.sessions[0].step, None, "{row}");
    }
}

/// `first`, a member's step checked by `check-a`; `second`, checked by `check-b`.
const TWO_CHECKED: &str = r#"[[steps]]
name = "first"
member = "writer"

[[steps.checks]]
name = "check-a"
member = "reviewer"

[[steps]]
name = "second"
member = "writer"

[[steps.checks]]
name = "check-b"
member = "reviewer"
"#;

/// Attempt 1 of [`TWO_CHECKED`], completed: each step in its session, its check approving in
/// its own.
fn completed_twice_checked() -> Vec<QuestEvent> {
    let mut events = vec![attempt(1)];
    events.extend(nth_turn("first", None, 1, 1, text("one")));
    events.extend(nth_turn("check-a", Some("first"), 1, 2, data(approves())));
    events.extend(nth_turn("second", None, 1, 3, text("two")));
    events.extend(nth_turn("check-b", Some("second"), 1, 4, data(approves())));
    events.push(result(QuestOutcome::Completed));
    events
}

#[test]
fn a_repeated_attempt_keeps_the_earlier_sessions() {
    let quest = quest(TWO_CHECKED);
    let mut first_ran = completed_twice_checked();
    first_ran.push(attempt(2));
    first_ran.extend(nth_turn("first", None, 1, 1, text("one again")));
    first_ran.extend(nth_turn("check-a", Some("first"), 1, 2, data(approves())));
    let at_second = || Position::Fresh {
        index: 1,
        previous: Some(Previous {
            name: name("first"),
            output: json!("one again"),
        }),
    };
    let mut opened_again = first_ran.clone();
    opened_again.extend([attempt(3), result(QuestOutcome::Interrupted)]);
    let mut only_opened = completed_twice_checked();
    only_opened.push(attempt(2));
    let at_first = Position::Fresh {
        index: 0,
        previous: None,
    };
    for (row, events, expected) in [
        ("attempt 2's first step finished", first_ran, at_second()),
        (
            "attempt 3 opened and interrupted",
            opened_again,
            at_second(),
        ),
        ("attempt 2 only opened", only_opened, at_first),
    ] {
        let progress = replay(&quest, events).expect(row);

        assert_eq!(progress.position, expected, "{row}");
        assert_eq!(
            progress.sessions[1],
            StepSessions {
                step: Some(session_id(3)),
                checks: vec![Some(session_id(4))],
            },
            "{row}"
        );
    }
}

#[test]
fn an_ask_user_event_of_a_check_is_refused() {
    let quest = quest(ASKS);
    let mut events = vec![attempt(1)];
    events.extend(nth_turn("plan", None, 1, 2, status("draft")));
    events.push(asked("review"));

    let error = replay(&quest, events).expect_err("a check does not ask");
    assert!(error.0.contains("review"), "{error:?}");
}

#[test]
fn a_turn_no_turn_can_follow_is_refused() {
    let quest = quest(ASKS);
    let events = vec![attempt(1), started("plan", None, u32::MAX)];

    let error = replay(&quest, events).expect_err("no turn follows it");
    assert!(error.0.contains("plan"), "{error:?}");
}

#[test]
fn a_repeated_attempt_keeps_a_check_s_session_when_its_step_s_was_removed() {
    let quest = quest(TWO_CHECKED);
    let mut events = completed_twice_checked();
    // Attempt 2's first step goes on in a new session, its own removed, and the attempt is
    // interrupted before the step's check starts.
    events.push(attempt(2));
    events.extend(nth_turn("first", None, 1, 9, text("one again")));
    events.push(result(QuestOutcome::Interrupted));

    let progress = replay(&quest, events).expect("a position");

    let Position::Checking { checks, .. } = &progress.position else {
        panic!("the step's check goes on: {:?}", progress.position);
    };
    assert_eq!(checks[0].session, Some(session_id(2)), "{checks:?}");
}

#[test]
fn an_answer_that_recorded_no_session_continues_the_asking_step_s() {
    // `next` names a field that the asking output lacks and that the quest's loop never reached.
    let quest = quest(
        r#"[[steps]]
name = "plan"
member = "writer"
output-schema = "plan.json"
ask-user = [{ when = { output.status = "questions" } }]
next = [{ when = { output.route = "end" }, to = "end" }]

[[steps]]
name = "note"
member = "writer"
"#,
    );
    let mut events = vec![attempt(1)];
    events.extend(nth_turn("plan", None, 1, 2, status("questions")));
    events.extend([asked("plan"), result(QuestOutcome::InputRequired)]);
    events.extend([attempt(1), started("plan", None, 2)]);

    let progress = replay(&quest, events).expect("a position");

    assert_eq!(
        progress.position,
        Position::Continue {
            index: 0,
            previous: None,
            session: session_id(2),
            checks: Vec::new(),
        }
    );
}
