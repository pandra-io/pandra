use pandra_protocol::{
    FinalAnswer, Outcome, QuestId, QuestOutcome, QuestResult, RunResult, SessionId, Timestamp,
    Usage,
};
use serde_json::{Value, json};

use super::*;

const NO_USAGE: Usage = Usage {
    input_tokens: None,
    output_tokens: None,
    cached_input_tokens: None,
    cost_usd: None,
};

/// The time of the event at `second` of the sequence.
fn at(second: u32) -> Timestamp {
    format!("2026-11-28T06:00:{second:02}Z")
        .parse()
        .expect("a valid time")
}

/// The history of `events`, the event at index `i` recorded at `at(i)`.
fn history(events: Vec<QuestEvent>) -> Vec<QuestTurn> {
    let mut history = History::default();
    for (second, event) in (0..).zip(events) {
        history.visit(&RecordedQuestEvent {
            event,
            recorded_at: at(second),
        });
    }
    history.into_turns()
}

fn quest(attempt: u32) -> QuestEvent {
    QuestEvent::Quest {
        name: "change".to_owned(),
        id: QuestId::from_random_bytes([7; 16]),
        attempt,
        workspace: "/work/app".to_owned(),
    }
}

fn step(name: &str, check_of: Option<&str>, turn: u32) -> QuestEvent {
    QuestEvent::Step {
        step: name.to_owned(),
        check_of: check_of.map(str::to_owned),
        member: Some("writer".to_owned()),
        run: None,
        turn,
    }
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

fn answer(step: Option<&str>, answer: FinalAnswer) -> QuestEvent {
    QuestEvent::Answer(Tagged {
        step: step.map(str::to_owned),
        event: answer,
    })
}

fn run(session: Option<u8>, outcome: Outcome) -> RunResult {
    RunResult {
        session_id: session.map(|byte| SessionId::from_random_bytes([byte; 16])),
        outcome,
        exit_code: 0,
        usage: NO_USAGE,
        skills: None,
        refused_beyond_limit: 0,
    }
}

fn ended(step: &str, result: RunResult) -> QuestEvent {
    QuestEvent::StepResult(StepResult {
        step: step.to_owned(),
        result,
    })
}

fn result(outcome: QuestOutcome) -> QuestEvent {
    QuestEvent::Result(QuestResult {
        quest_id: Some(QuestId::from_random_bytes([7; 16])),
        outcome,
        exit_code: 0,
        usage: NO_USAGE,
    })
}

fn turn(attempt: u32, step: &str, check_of: Option<&str>, turn: u32) -> QuestTurn {
    QuestTurn {
        attempt,
        step: step.to_owned(),
        check_of: check_of.map(str::to_owned),
        turn,
        started_at: at(0),
        ended_at: None,
        answer: None,
        result: None,
    }
}

#[test]
fn interleaved_checks_take_their_own_answers() {
    let refused = json!({"approved": false, "findings": [{"priority": 1, "message": "Add a test."}], "notes": ""});
    let approved =
        json!({"approved": true, "findings": [{"priority": 3, "message": "A nit."}], "notes": ""});
    let turns = history(vec![
        quest(1),
        step("implement", None, 1),
        answer(Some("implement"), text("Done.")),
        ended("implement", run(Some(1), Outcome::Completed)),
        step("style", Some("implement"), 1),
        step("tests", Some("implement"), 1),
        answer(Some("tests"), data(refused.clone())),
        answer(Some("style"), data(approved.clone())),
        ended("tests", run(Some(3), Outcome::Completed)),
        ended("style", run(Some(2), Outcome::Completed)),
    ]);
    assert_eq!(
        turns,
        vec![
            QuestTurn {
                started_at: at(1),
                ended_at: Some(at(3)),
                answer: Some(text("Done.")),
                result: Some(run(Some(1), Outcome::Completed)),
                ..turn(1, "implement", None, 1)
            },
            QuestTurn {
                started_at: at(4),
                ended_at: Some(at(9)),
                answer: Some(data(approved)),
                result: Some(run(Some(2), Outcome::Completed)),
                ..turn(1, "style", Some("implement"), 1)
            },
            QuestTurn {
                started_at: at(5),
                ended_at: Some(at(8)),
                answer: Some(data(refused)),
                result: Some(run(Some(3), Outcome::Completed)),
                ..turn(1, "tests", Some("implement"), 1)
            },
        ]
    );
}

#[test]
fn an_answer_to_the_user_stays_in_its_attempt() {
    let turns = history(vec![
        quest(1),
        step("plan", None, 1),
        answer(Some("plan"), text("Questions?")),
        ended("plan", run(Some(1), Outcome::Completed)),
        result(QuestOutcome::InputRequired),
        quest(1),
        step("plan", None, 2),
        ended("plan", run(Some(1), Outcome::Completed)),
        quest(2),
        step("plan", None, 1),
    ]);
    assert_eq!(
        turns,
        vec![
            QuestTurn {
                started_at: at(1),
                ended_at: Some(at(3)),
                answer: Some(text("Questions?")),
                result: Some(run(Some(1), Outcome::Completed)),
                ..turn(1, "plan", None, 1)
            },
            QuestTurn {
                started_at: at(6),
                ended_at: Some(at(7)),
                result: Some(run(Some(1), Outcome::Completed)),
                ..turn(1, "plan", None, 2)
            },
            QuestTurn {
                started_at: at(9),
                ..turn(2, "plan", None, 1)
            },
        ]
    );
}

#[test]
fn a_turn_without_an_end_has_nulls() {
    let turns = history(vec![
        quest(1),
        step("implement", None, 1),
        step("code", Some("implement"), 1),
        ended("code", run(Some(2), Outcome::Interrupted)),
        step("review", Some("implement"), 1),
        answer(Some("review"), text("Looks fine.")),
    ]);
    assert_eq!(
        turns,
        vec![
            QuestTurn {
                started_at: at(1),
                ..turn(1, "implement", None, 1)
            },
            QuestTurn {
                started_at: at(2),
                ended_at: Some(at(3)),
                result: Some(run(Some(2), Outcome::Interrupted)),
                ..turn(1, "code", Some("implement"), 1)
            },
            QuestTurn {
                started_at: at(4),
                answer: Some(text("Looks fine.")),
                ..turn(1, "review", Some("implement"), 1)
            },
        ]
    );
}

#[test]
fn the_quest_s_own_answer_is_no_entry() {
    let verdict = json!({"approved": true, "findings": [], "notes": ""});
    let turns = history(vec![
        quest(1),
        step("note", None, 1),
        answer(Some("note"), text("Noted.")),
        ended("note", run(Some(1), Outcome::Completed)),
        step("tests", Some("note"), 1),
        answer(Some("tests"), data(verdict.clone())),
        ended("tests", run(None, Outcome::Completed)),
        answer(Some("ghost"), text("No turn's.")),
        answer(None, text("The quest's output.")),
        result(QuestOutcome::Completed),
    ]);
    assert_eq!(
        turns,
        vec![
            QuestTurn {
                started_at: at(1),
                ended_at: Some(at(3)),
                answer: Some(text("Noted.")),
                result: Some(run(Some(1), Outcome::Completed)),
                ..turn(1, "note", None, 1)
            },
            QuestTurn {
                started_at: at(4),
                ended_at: Some(at(6)),
                answer: Some(data(verdict)),
                result: Some(run(None, Outcome::Completed)),
                ..turn(1, "tests", Some("note"), 1)
            },
        ]
    );
}
