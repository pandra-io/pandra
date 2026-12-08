//! The end of a quest's events, which tells whether the quest waits for the user.

use std::io::Write as _;

use pandra_protocol::{FinalAnswer, QuestEvent, RecordedQuestEvent, Tagged};

use super::{Fixture, append, kept, quest_event, quest_id, record, step_event};

/// What [`Sessions::quest_tail`] gives.
type Tail = Option<(Vec<u8>, bool)>;

/// The tail of a quest's events after `events` and then the bytes `then` were appended, under a
/// budget of `budget`, and what is left of the budget.
fn tail_of(events: &[RecordedQuestEvent], then: &[u8], budget: u64) -> (Tail, u64) {
    let fixture = Fixture::new();
    let id = quest_id(1);
    let mut created = fixture
        .sessions
        .create_quest(&record(id), "")
        .expect("create");
    for event in events {
        append(&mut created.events, event);
    }
    created.events.write_all(then).expect("write the rest");
    let mut left = budget;
    let tail = fixture.sessions.quest_tail(&id, &mut left).expect("tail");
    (tail, left)
}

/// `event` as one line of the events file.
fn line_of(event: &RecordedQuestEvent) -> Vec<u8> {
    let mut line = serde_json::to_vec(event).expect("serialize");
    line.push(b'\n');
    line
}

/// A row of [`the_tail_of_a_quest_holds_its_last_lines`]: its name, the events and the bytes after
/// them, the budget, and the tail with what is left of the budget.
type TailRow<'a> = (&'a str, Vec<RecordedQuestEvent>, &'a [u8], u64, Tail, u64);

#[test]
fn the_tail_of_a_quest_holds_its_last_lines() {
    let first = kept(quest_event(quest_id(1)));
    let small = kept(step_event());
    let long = kept(QuestEvent::Answer(Tagged {
        step: Some("a".to_owned()),
        event: FinalAnswer {
            text: Some("y".repeat(70 * 1024)),
            data: None,
        },
    }));
    let both = [line_of(&first), line_of(&small)].concat();
    let both_len = u64::try_from(both.len()).expect("fits");
    let partial: &[u8] = br#"{"type":"step""#;
    let rows: Vec<TailRow<'_>> = vec![
        (
            "two events within the bound",
            vec![first.clone(), small.clone()],
            b"",
            1_000_000,
            Some((both.clone(), true)),
            1_000_000 - both_len,
        ),
        (
            "two events, then an event not yet written to its end",
            vec![first.clone(), small.clone()],
            partial,
            1_000_000,
            Some((both, true)),
            1_000_000 - both_len - 14,
        ),
        (
            "a long first event, then a small one",
            vec![long, small.clone()],
            b"",
            1_000_000,
            Some((line_of(&small), false)),
            1_000_000 - 64 * 1024,
        ),
        (
            "an empty file",
            Vec::new(),
            b"",
            10,
            Some((Vec::new(), true)),
            10,
        ),
        (
            "a budget one byte short",
            vec![first, small],
            b"",
            both_len - 1,
            None,
            both_len - 1,
        ),
    ];
    for (label, events, then, budget, expected, left) in rows {
        assert_eq!(tail_of(&events, then, budget), (expected, left), "{label}");
    }
}
