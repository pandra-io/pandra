use std::io::Write as _;

use pandra_fs::{Dirs, EnvVars};
use pandra_protocol::{ErrorCode, Origin, RecordedQuestEvent, Usage};
use pandra_state::testing::quest_record;
use pandra_test_support::TempDir;

use super::*;

const ID: [u8; 16] = [7; 16];

fn quest(attempt: u32) -> QuestEvent {
    QuestEvent::Quest {
        name: "change".to_owned(),
        id: QuestId::from_random_bytes(ID),
        attempt,
        workspace: "/work/app".to_owned(),
    }
}

fn step(name: &str, turn: u32) -> QuestEvent {
    QuestEvent::Step {
        step: name.to_owned(),
        check_of: None,
        member: Some("writer".to_owned()),
        run: None,
        turn,
    }
}

fn answer(step: Option<&str>, text: String) -> QuestEvent {
    QuestEvent::Answer(Tagged {
        step: step.map(str::to_owned),
        event: FinalAnswer {
            text: Some(text),
            data: None,
        },
    })
}

/// The quest's own error, whose message is `bytes` long.
fn error(bytes: usize) -> QuestEvent {
    QuestEvent::Error(Tagged {
        step: None,
        event: ErrorObject {
            code: ErrorCode::Interrupted,
            origin: Origin::Pandra,
            message: "e".repeat(bytes),
            issues: Vec::new(),
            details: None,
            remediation: Vec::new(),
        },
    })
}

fn result(outcome: QuestOutcome) -> QuestEvent {
    QuestEvent::Result(QuestResult {
        quest_id: Some(QuestId::from_random_bytes(ID)),
        outcome,
        exit_code: 0,
        usage: Usage {
            input_tokens: None,
            output_tokens: None,
            cached_input_tokens: None,
            cost_usd: None,
        },
    })
}

/// A first attempt whose step `plan` asked the user on its second turn.
fn waiting() -> Vec<QuestEvent> {
    vec![
        quest(1),
        step("plan", 1),
        answer(Some("plan"), "x".to_owned()),
        step("plan", 2),
        answer(Some("plan"), "Questions?".to_owned()),
        QuestEvent::AskUser {
            step: "plan".to_owned(),
        },
        answer(None, "Questions?".to_owned()),
        result(QuestOutcome::InputRequired),
    ]
}

/// What a resume that took the waiting quest over and was interrupted before the answer's turn
/// writes, with an error of `bytes`.
fn stopped_resume(bytes: usize) -> Vec<QuestEvent> {
    vec![quest(1), error(bytes), result(QuestOutcome::Interrupted)]
}

/// What the tail of an output tells, by name, and whether [`WaitingFor`] over every line of the
/// output says the quest waits, with the turn it waits for.
type Told = (&'static str, bool, Option<Asked>);

/// `events` as the lines a quest keeps.
fn lines(events: &[QuestEvent]) -> Vec<String> {
    events
        .iter()
        .map(|event| {
            let kept = RecordedQuestEvent {
                event: event.clone(),
                recorded_at: "2026-11-21T06:10:03Z".parse().expect("a time"),
            };
            serde_json::to_string(&kept).expect("JSON")
        })
        .collect()
}

/// What [`Told`] says of an output of `lines`.
fn told(lines: &[String]) -> Told {
    let home = TempDir::new();
    let dirs =
        Dirs::from_env(&EnvVars::from_vars([("HOME".into(), home.path().into())])).expect("dirs");
    let sessions = Sessions::open(&dirs).expect("open the sessions");
    let id = QuestId::from_random_bytes(ID);
    let mut created = sessions
        .create_quest(&quest_record(id), "")
        .expect("create");
    for line in lines {
        writeln!(created.events, "{line}").expect("write the line");
    }
    drop(created);
    let mut budget = u64::MAX;
    let tail = match tail_waits(&sessions, &id, &mut budget) {
        Tail::Waits => "waits",
        Tail::Ended => "ended",
        Tail::Unknown(_) => "unknown",
    };
    let mut whole = WaitingFor::default();
    budget = u64::MAX;
    sessions
        .visit_quest_lines(&id, &mut budget, |line: AttemptLine| {
            whole.mark(line.mark());
        })
        .expect("read the output");
    (tail, whole.waits(), whole.asked().cloned())
}

#[test]
fn the_tail_tells_what_the_whole_output_tells() {
    let asked = Some(Asked {
        step: "plan".to_owned(),
        turn: 2,
    });
    let long = 70 * 1024;
    let rows: Vec<(&str, Vec<QuestEvent>, Told)> = vec![
        ("a waiting quest", waiting(), ("waits", true, asked.clone())),
        (
            "a resume that stopped before the answer's turn",
            [waiting(), stopped_resume(10)].concat(),
            ("waits", true, asked.clone()),
        ),
        (
            "the same, with an error that pushes the wait out of the tail",
            [waiting(), stopped_resume(long)].concat(),
            ("unknown", true, asked),
        ),
        (
            "a completed quest whose output is longer than the tail",
            vec![
                quest(1),
                step("plan", 1),
                answer(None, "y".repeat(long)),
                result(QuestOutcome::Completed),
            ],
            ("ended", false, None),
        ),
        (
            "a failed quest whose own error is longer than the tail",
            vec![
                quest(1),
                step("plan", 1),
                error(long),
                result(QuestOutcome::Failed),
            ],
            ("unknown", false, None),
        ),
        (
            "the answer's turn started",
            [waiting(), vec![quest(1), step("plan", 3)]].concat(),
            ("ended", false, None),
        ),
        ("an empty output", Vec::new(), ("ended", false, None)),
    ];
    for (label, events, expected) in rows {
        assert_eq!(told(&lines(&events)), expected, "{label}");
    }
    // A line that reads as a completed result only to a reader that skips its other fields.
    let malformed =
        r#"{"type":"result","outcome":"completed","recorded_at":"2026-11-21T06:10:03Z"}"#;
    assert_eq!(
        told(&[lines(&waiting()), vec![malformed.to_owned()]].concat()),
        (
            "unknown",
            true,
            Some(Asked {
                step: "plan".to_owned(),
                turn: 2,
            })
        ),
        "a result without its exit code and usage"
    );
}
