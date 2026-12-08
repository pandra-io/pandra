//! The position a quest's events give: each way a quest stops, a turn judged by its
//! `step_result`, and a new step turn closing the round.

use std::collections::BTreeSet;

use pandra_project::{QuestBudget, QuestEntry};
use pandra_protocol::{
    FinalAnswer, Outcome, QuestEvent, QuestId, QuestOutcome, QuestResult, RunResult, SessionId,
    SessionStarted, StepResult, Tagged, Usage,
};
use serde_json::{Value, json};

use super::super::checks::{CheckState, RoundState, Slot, opening_slots};
use super::*;

mod answers;

/// The members of the guild the quests below belong to.
const MEMBERS: [&str; 2] = ["writer", "reviewer"];

/// `first`, a command; `plan`, a member's step with a schema; `implement`, checked by `fast`, a
/// command, and `review` and `audit`, members; and `note`.
const STEPS: &str = r#"[[steps]]
name = "first"
run = "echo first-out"

[[steps]]
name = "plan"
member = "writer"
output-schema = "plan.json"

[[steps]]
name = "implement"
member = "writer"

[[steps.checks]]
name = "fast"
run = "true"

[[steps.checks]]
name = "review"
member = "reviewer"

[[steps.checks]]
name = "audit"
member = "reviewer"

[[steps]]
name = "note"
member = "writer"
"#;

fn quest(text: &str) -> Quest {
    let entry = QuestEntry {
        name: name("q"),
        path: "quests/q".to_owned(),
        location: pandra_project::Location { line: 1, column: 1 },
    };
    let members: BTreeSet<String> = MEMBERS.iter().map(|&member| member.to_owned()).collect();
    Quest::parse(&entry, text, &members, &mut QuestBudget::default()).expect("a valid quest file")
}

fn name(text: &str) -> AgentName {
    text.parse().expect("a name")
}

fn session_id(byte: u8) -> SessionId {
    SessionId::from_random_bytes([byte; 16])
}

const NO_USAGE: Usage = Usage {
    input_tokens: None,
    output_tokens: None,
    cached_input_tokens: None,
    cost_usd: None,
};

fn attempt(attempt: u32) -> QuestEvent {
    QuestEvent::Quest {
        name: "q".to_owned(),
        id: QuestId::from_random_bytes([1; 16]),
        attempt,
        workspace: "/work".to_owned(),
    }
}

/// The `step` event of a turn of `step`, or of a check of `check_of`.
fn started(step: &str, check_of: Option<&str>, turn: u32) -> QuestEvent {
    QuestEvent::Step {
        step: step.to_owned(),
        check_of: check_of.map(str::to_owned),
        member: None,
        run: None,
        turn,
    }
}

fn session(step: &str, byte: u8) -> QuestEvent {
    QuestEvent::Session(Tagged {
        step: Some(step.to_owned()),
        event: SessionStarted {
            network: None,
            session_id: session_id(byte),
            run_id: Some(
                "4b1d0e9a2c7f5b6e8d3c1a0f9e8d7c6b"
                    .parse()
                    .expect("a run ID"),
            ),
            name: None,
            agent: "writer".to_owned(),
            package_digest: pandra_package::Digest::sha256(b"writer"),
            harness: pandra_protocol::HarnessKind::ClaudeCode,
            workspace: "/work".to_owned(),
            backend: pandra_protocol::Backend::Host,
        },
    })
}

fn text(text: &str) -> FinalAnswer {
    FinalAnswer {
        text: Some(text.to_owned()),
        data: None,
    }
}

fn data(data: Value) -> FinalAnswer {
    FinalAnswer {
        text: None,
        data: Some(data),
    }
}

fn approves() -> Value {
    json!({ "approved": true, "findings": [] })
}

fn refuses() -> Value {
    json!({ "approved": false, "findings": [] })
}

fn answer(step: &str, answer: FinalAnswer) -> QuestEvent {
    QuestEvent::Answer(Tagged {
        step: Some(step.to_owned()),
        event: answer,
    })
}

fn ended(step: &str, outcome: Outcome, exit_code: i32) -> QuestEvent {
    QuestEvent::StepResult(StepResult {
        step: step.to_owned(),
        result: RunResult {
            refused_beyond_limit: 0,
            session_id: None,
            outcome,
            exit_code,
            skills: None,
            usage: NO_USAGE,
        },
    })
}

/// A whole turn of `step` that ended with `answer`.
fn turn(step: &str, check_of: Option<&str>, answer_given: FinalAnswer) -> Vec<QuestEvent> {
    vec![
        started(step, check_of, 1),
        self::answer(step, answer_given),
        ended(step, Outcome::Completed, 0),
    ]
}

/// A member's whole turn of `step` in the session `byte` that ended with `answer`.
fn member_turn(
    step: &str,
    check_of: Option<&str>,
    byte: u8,
    given: FinalAnswer,
) -> Vec<QuestEvent> {
    vec![
        started(step, check_of, 1),
        session(step, byte),
        answer(step, given),
        ended(step, Outcome::Completed, 0),
    ]
}

fn replay(quest: &Quest, events: Vec<QuestEvent>) -> Result<Progress, ProgressError> {
    let mut replay = Replay::new(quest);
    for event in events {
        replay.visit(event);
    }
    replay.finish(FailedStep::StartsOver)
}

fn position(quest: &Quest, events: Vec<QuestEvent>) -> Position {
    replay(quest, events).expect("a position").position
}

/// The steps `first` and `plan` finished.
fn first_two() -> Vec<QuestEvent> {
    let mut events = turn("first", None, text("first-out"));
    events.extend(member_turn("plan", None, 2, data(json!({ "ok": true }))));
    events
}

fn plan_previous() -> Previous {
    Previous {
        name: name("plan"),
        output: json!({ "ok": true }),
    }
}

fn check(byte: Option<u8>, round: Option<RoundState>, refused: Option<Value>) -> CheckState {
    CheckState {
        session: byte.map(session_id),
        turns: 0,
        refused,
        ran: true,
        round,
    }
}

#[test]
fn nothing_ran_starts_the_first_step() {
    let quest = quest(STEPS);
    for (row, events) in [("no event", vec![]), ("a quest event", vec![attempt(1)])] {
        let progress = replay(&quest, events).expect(row);
        assert_eq!(
            progress.position,
            Position::Fresh {
                index: 0,
                previous: None
            },
            "{row}"
        );
        assert_eq!(progress.attempt, 2, "{row}");
        assert_eq!(progress.outputs, BTreeMap::new(), "{row}");
    }
}

#[test]
fn finished_steps_keep_their_outputs() {
    let quest = quest(STEPS);
    let mut events = first_two();
    events.push(started("implement", None, 1));

    let progress = replay(&quest, events).expect("a position");

    assert_eq!(
        progress.outputs,
        BTreeMap::from([
            (name("first"), json!("first-out")),
            (name("plan"), json!({ "ok": true })),
        ])
    );
    assert_eq!(
        progress.position,
        Position::Fresh {
            index: 2,
            previous: Some(plan_previous())
        }
    );
}

#[test]
fn a_member_turn_without_its_result_continues_its_session() {
    let quest = quest(STEPS);
    let mut cut = turn("first", None, text("first-out"));
    cut.extend([started("plan", None, 1), session("plan", 2)]);
    assert_eq!(
        position(&quest, cut),
        Position::Continue {
            index: 1,
            previous: Some(Previous {
                name: name("first"),
                output: json!("first-out"),
            }),
            session: session_id(2),
            checks: vec![],
        }
    );

    // The send-back turn after a refusal is cut short: the turn continues, and the refusal stays
    // for the round that judges its answer.
    let mut sent_back = first_two();
    sent_back.extend(member_turn("implement", None, 3, text("done")));
    sent_back.extend(turn("fast", Some("implement"), data(approves())));
    sent_back.extend(member_turn("review", Some("implement"), 4, data(refuses())));
    sent_back.extend(member_turn("audit", Some("implement"), 5, data(approves())));
    sent_back.extend([started("implement", None, 2), session("implement", 3)]);
    assert_eq!(
        position(&quest, sent_back),
        Position::Continue {
            index: 2,
            previous: Some(plan_previous()),
            session: session_id(3),
            checks: vec![
                check(None, None, None),
                check(Some(4), None, Some(refuses())),
                check(Some(5), None, None),
            ],
        }
    );
}

#[test]
fn an_answer_before_a_failed_result_is_cut_short() {
    let quest = quest(STEPS);
    let mut step = first_two();
    step.extend([
        started("implement", None, 1),
        session("implement", 3),
        answer("implement", text("done")),
        ended("implement", Outcome::Failed, 1),
    ]);
    assert!(
        matches!(position(&quest, step), Position::Continue { index: 2, .. }),
        "a step's turn"
    );

    let mut check_turn = first_two();
    check_turn.extend(member_turn("implement", None, 3, text("done")));
    check_turn.extend(turn("fast", Some("implement"), data(approves())));
    check_turn.extend([
        started("review", Some("implement"), 1),
        session("review", 4),
        answer("review", data(approves())),
        ended("review", Outcome::Interrupted, 130),
    ]);
    check_turn.extend(member_turn("audit", Some("implement"), 5, data(approves())));
    let Position::Checking { checks, .. } = position(&quest, check_turn) else {
        panic!("the step's checks go on");
    };
    assert_eq!(
        checks[1],
        check(Some(4), Some(RoundState::CutShort), None),
        "a check's turn"
    );
}

#[test]
fn a_command_step_that_did_not_end_starts_fresh() {
    let quest = quest(STEPS);
    let events = vec![
        started("first", None, 1),
        ended("first", Outcome::Failed, 1),
    ];
    assert_eq!(
        position(&quest, events),
        Position::Fresh {
            index: 0,
            previous: None
        }
    );
}

#[test]
fn verdicts_of_the_round_stand() {
    let quest = quest(STEPS);
    let mut events = first_two();
    events.extend(member_turn("implement", None, 3, text("done")));
    events.extend(turn("fast", Some("implement"), data(approves())));
    events.extend(member_turn("review", Some("implement"), 4, data(refuses())));
    events.extend([started("audit", Some("implement"), 1), session("audit", 5)]);

    assert_eq!(
        position(&quest, events),
        Position::Checking {
            index: 2,
            previous: Some(plan_previous()),
            answer: text("done"),
            session: session_id(3),
            checks: vec![
                check(None, Some(RoundState::Approved), None),
                check(Some(4), Some(RoundState::Refused), Some(refuses())),
                check(Some(5), Some(RoundState::CutShort), None),
            ],
        }
    );
}

/// `a`, a command whose output picks where the quest goes, then `b` and `c`.
const SWITCHED: &str = r#"[[steps]]
name = "a"
run = "echo go"
next = [
  { when = { output = "skip" }, to = "c" },
  { when = { output = "fail" }, to = "fail" },
  { when = { output = "end" }, to = "end" },
]

[[steps]]
name = "b"
run = "echo b"

[[steps]]
name = "c"
run = "echo c"
"#;

#[test]
fn a_finished_step_goes_where_its_next_or_the_order_sends() {
    let switched = quest(SWITCHED);
    let ordered = quest(STEPS);
    let rows = [
        (
            "a next skips a step",
            &switched,
            turn("a", None, text("skip")),
            Position::Fresh {
                index: 2,
                previous: Some(Previous {
                    name: name("a"),
                    output: json!("skip"),
                }),
            },
        ),
        (
            "no next, so the following step",
            &ordered,
            first_two(),
            Position::Fresh {
                index: 2,
                previous: Some(plan_previous()),
            },
        ),
    ];
    for (row, quest, events, expected) in rows {
        assert_eq!(position(quest, events), expected, "{row}");
    }
}

#[test]
fn a_step_whose_next_failed_starts_over() {
    let fails = quest(SWITCHED);
    let lacks = quest(
        r#"[[steps]]
name = "a"
member = "writer"
output-schema = "a.json"
next = [{ when = { output.next = "b" }, to = "b" }]

[[steps]]
name = "b"
run = "echo b"
"#,
    );
    let rows = [
        ("next = \"fail\"", &fails, turn("a", None, text("fail"))),
        (
            "a field the output lacks",
            &lacks,
            member_turn("a", None, 2, data(json!({ "other": 1 }))),
        ),
    ];
    for (row, quest, events) in rows {
        assert_eq!(
            position(quest, events),
            Position::Fresh {
                index: 0,
                previous: None
            },
            "{row}"
        );
    }
}

#[test]
fn a_finished_last_step_completes() {
    let quest = quest(SWITCHED);
    let mut last = turn("a", None, text("go"));
    last.extend(turn("b", None, text("b")));
    last.extend(turn("c", None, text("c")));
    assert_eq!(
        position(&quest, last),
        Position::Complete { answer: text("c") },
        "the last step"
    );
    assert_eq!(
        position(&quest, turn("a", None, text("end"))),
        Position::Complete {
            answer: text("end")
        },
        "a next that said end"
    );
}

#[test]
fn a_completed_latest_attempt_is_reported() {
    let quest = quest(SWITCHED);
    let mut events = vec![attempt(1)];
    events.extend(turn("a", None, text("end")));
    events.push(QuestEvent::Result(QuestResult {
        quest_id: None,
        outcome: QuestOutcome::Completed,
        exit_code: 0,
        usage: NO_USAGE,
    }));
    assert_eq!(
        replay(&quest, events).expect("a position").latest,
        Some(QuestOutcome::Completed)
    );
}

#[test]
fn a_second_attempt_continues_from_the_first() {
    let quest = quest(STEPS);
    let mut events = vec![attempt(1)];
    events.extend(first_two());
    events.extend(member_turn("implement", None, 3, text("done")));
    events.extend(turn("fast", Some("implement"), data(approves())));
    events.extend([
        started("review", Some("implement"), 1),
        session("review", 4),
    ]);
    events.push(attempt(2));
    events.extend([
        started("review", Some("implement"), 1),
        session("review", 4),
        answer("review", data(refuses())),
        ended("review", Outcome::Completed, 0),
    ]);

    let progress = replay(&quest, events).expect("a position");

    assert_eq!(progress.attempt, 3);
    assert_eq!(
        progress.position,
        Position::Checking {
            index: 2,
            previous: Some(plan_previous()),
            answer: text("done"),
            session: session_id(3),
            checks: vec![
                check(None, Some(RoundState::Approved), None),
                check(Some(4), Some(RoundState::Refused), Some(refuses())),
                CheckState::default(),
            ],
        }
    );
}

#[test]
fn a_new_session_for_a_step_resets_its_checks() {
    let quest = quest(STEPS);
    let mut events = first_two();
    events.extend(member_turn("implement", None, 3, text("done")));
    events.extend(member_turn("review", Some("implement"), 4, data(refuses())));
    events.extend([started("implement", None, 1), session("implement", 6)]);

    assert_eq!(
        position(&quest, events),
        Position::Continue {
            index: 2,
            previous: Some(plan_previous()),
            session: session_id(6),
            checks: vec![CheckState::default(); 3],
        }
    );
}

#[test]
fn invalid_event_sequences_are_errors() {
    let quest = quest(STEPS);
    let mut missing_answer = first_two();
    missing_answer.extend([started("implement", None, 1), session("implement", 3)]);
    missing_answer.extend(member_turn(
        "review",
        Some("implement"),
        4,
        data(approves()),
    ));
    let rows = [
        ("unknown step name", vec![started("gone", None, 1)], "gone"),
        ("missing answer", missing_answer, "review"),
    ];
    for (name, events, expected) in rows {
        let error = replay(&quest, events).expect_err(name);
        assert!(error.0.contains(expected), "{name}: {error:?}");
    }
}

#[test]
fn a_continued_step_s_checks_judge_its_new_answer() {
    let quest = quest(STEPS);
    let mut events = first_two();
    events.extend(member_turn("implement", None, 3, text("done")));
    events.extend(turn("fast", Some("implement"), data(approves())));
    events.extend(member_turn("review", Some("implement"), 4, data(refuses())));
    events.extend(member_turn("audit", Some("implement"), 5, data(approves())));
    events.extend([started("implement", None, 2), session("implement", 3)]);

    let Position::Continue { checks, .. } = position(&quest, events) else {
        panic!("the step's turn continues");
    };
    assert_eq!(checks[1], check(Some(4), None, Some(refuses())));
    assert_eq!(
        opening_slots(&quest.steps[2], &checks),
        [Slot::Out, Slot::Waiting, Slot::Out]
    );
}

#[test]
fn a_step_that_starts_over_is_not_continued_in_its_old_session() {
    let quest = quest(
        r#"[[steps]]
name = "a"
member = "writer"
output-schema = "a.json"
next = [{ when = { output.next = "b" }, to = "b" }]

[[steps]]
name = "b"
run = "echo b"
"#,
    );
    let mut events = vec![attempt(1)];
    events.extend(member_turn("a", None, 2, data(json!({ "other": 1 }))));
    // The second attempt starts the step over and dies before its new session exists.
    events.extend([attempt(2), started("a", None, 1)]);

    assert_eq!(
        position(&quest, events),
        Position::Fresh {
            index: 0,
            previous: None
        }
    );
}

#[test]
fn an_attempt_after_a_finished_last_step_starts_from_its_first_step() {
    let quest = quest(
        r#"[[steps]]
name = "first"
run = "echo first-out"

[[steps]]
name = "last"
member = "writer"
"#,
    );
    // Attempt 1 finished both steps, and its owner died before its `result`.
    let finished = || {
        let mut events = vec![attempt(1)];
        events.extend(turn("first", None, text("first-out")));
        events.extend(member_turn("last", None, 2, text("done")));
        events.push(attempt(2));
        events
    };
    let mut ran = finished();
    ran.push(started("first", None, 1));
    let rows = [
        (
            "a step ran",
            ran,
            Position::Fresh {
                index: 0,
                previous: None,
            },
        ),
        (
            "no step ran",
            finished(),
            Position::Complete {
                answer: text("done"),
            },
        ),
    ];
    for (row, events, expected) in rows {
        assert_eq!(position(&quest, events), expected, "{row}");
    }
}

/// `a`, a member's step checked by `c`, which fails the quest when its status is `blocked`.
const BLOCKS: &str = r#"[[steps]]
name = "a"
member = "writer"
output-schema = "a.json"
next = [{ when = { output.status = "blocked" }, to = "fail" }]

[[steps.checks]]
name = "c"
member = "reviewer"
"#;

/// Attempt 1, in which `a` of [`BLOCKS`] answered in the session 2 and `c` approved in the
/// session 3, so `a` failed the quest; then attempt 2 started `a` again.
fn blocked_then_started() -> Vec<QuestEvent> {
    let mut events = vec![attempt(1)];
    events.extend(member_turn(
        "a",
        None,
        2,
        data(json!({ "status": "blocked" })),
    ));
    events.extend(member_turn("c", Some("a"), 3, data(approves())));
    events.extend([attempt(2), started("a", None, 1)]);
    events
}

#[test]
fn a_told_turn_that_reached_no_session_is_told_again() {
    let quest = quest(BLOCKS);
    let finished = |failed| {
        let mut replay = Replay::new(&quest);
        for event in blocked_then_started() {
            replay.visit(event);
        }
        let progress = replay.finish(failed).expect("a position");
        (progress.position, progress.sessions)
    };

    assert_eq!(
        finished(FailedStep::GoesOn),
        (
            Position::Told {
                index: 0,
                previous: None,
                session: session_id(2),
                checks: vec![CheckState {
                    session: Some(session_id(3)),
                    ..CheckState::default()
                }],
            },
            vec![StepSessions {
                step: Some(session_id(2)),
                checks: vec![Some(session_id(3))],
            }],
        )
    );
    assert_eq!(
        finished(FailedStep::StartsOver),
        (
            Position::Fresh {
                index: 0,
                previous: None,
            },
            vec![StepSessions {
                step: None,
                checks: vec![None],
            }],
        )
    );
}

#[test]
fn a_turn_in_the_session_a_step_started_over_from_keeps_its_checks_sessions() {
    let quest = quest(BLOCKS);
    let rows = [
        (
            "same session",
            2,
            vec![CheckState {
                session: Some(session_id(3)),
                ..CheckState::default()
            }],
        ),
        ("new session", 9, vec![CheckState::default()]),
    ];
    for (row, byte, checks) in rows {
        let mut events = blocked_then_started();
        events.push(session("a", byte));

        assert_eq!(
            position(&quest, events),
            Position::Continue {
                index: 0,
                previous: None,
                session: session_id(byte),
                checks,
            },
            "{row}"
        );
    }
}

#[test]
fn a_command_step_that_started_over_and_ended_goes_on() {
    let quest = quest(SWITCHED);
    let mut events = vec![attempt(1)];
    events.extend(turn("a", None, text("fail")));
    events.push(attempt(2));
    events.extend(turn("a", None, text("go")));

    for failed in [FailedStep::StartsOver, FailedStep::GoesOn] {
        let mut replay = Replay::new(&quest);
        for event in events.clone() {
            replay.visit(event);
        }
        assert_eq!(
            replay.finish(failed).expect("a position").position,
            Position::Fresh {
                index: 1,
                previous: Some(Previous {
                    name: name("a"),
                    output: json!("go"),
                }),
            },
            "{failed:?}"
        );
    }
}
