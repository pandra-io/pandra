use pandra_fs::CancelToken;
use pandra_protocol::{Outcome, RunId, SessionId, SessionName};

use super::*;

fn run(n: u8) -> RunId {
    format!("{n:032x}").parse().expect("a run ID")
}

fn session(n: u8) -> SessionId {
    format!("{:032x}", 0xf0 + u32::from(n))
        .parse()
        .expect("a session ID")
}

/// A completed child whose whole answer is `text`.
fn completed(text: &str) -> ChildEnding {
    ChildEnding {
        outcome: Outcome::Completed,
        exit_code: Some(0),
        text: Some(text.to_owned()),
        text_bytes: byte_len(text),
    }
}

/// Reserves a place for the run `n` and binds it to the session `n`.
fn bound(children: &Arc<Children>, n: u8) -> Reservation {
    let mut reservation = children.reserve(run(n)).expect("a place");
    reservation.bind(session(n), None);
    reservation
}

#[test]
fn a_fifth_child_is_refused() {
    let children = Children::new(CancelToken::new());
    let mut held: Vec<Reservation> = (1..=4)
        .map(|n| children.reserve(run(n)).expect("a place"))
        .collect();

    assert!(matches!(children.reserve(run(5)), Err(Refusal::Full)));
    held.pop();
    assert!(
        children.reserve(run(5)).is_ok(),
        "a dropped reservation frees its place"
    );
}

#[test]
fn a_run_that_ended_admits_no_child() {
    let empty = Children::new(CancelToken::new());
    assert!(empty.try_end(), "nothing holds an empty run");
    assert!(matches!(empty.reserve(run(1)), Err(Refusal::Ending)));

    let reserved = Children::new(CancelToken::new());
    let reservation = reserved.reserve(run(1)).expect("a place");
    assert!(!reserved.try_end(), "a reservation holds the run");
    drop(reservation);

    let kept = Children::new(CancelToken::new());
    bound(&kept, 1).commit(completed("done"));
    assert!(!kept.try_end(), "a kept outcome holds the run");
    assert!(
        kept.reserve(run(2)).is_ok(),
        "a run that did not end admits"
    );
}

#[test]
fn a_kept_outcome_holds_its_place_until_its_delivery_ends() {
    let children = Children::new(CancelToken::new());
    let mut held: Vec<Reservation> = (1..=4).map(|n| bound(&children, n)).collect();
    held.remove(1).commit(completed("LGTM"));
    assert!(children.holds());
    assert!(matches!(children.reserve(run(5)), Err(Refusal::Full)));

    let delivery = children.take_outcomes();

    assert_eq!(
        delivery.outcomes(),
        [ChildOutcome {
            session: session(2),
            name: None,
            ending: completed("LGTM"),
        }]
    );
    assert!(
        matches!(children.reserve(run(5)), Err(Refusal::Full)),
        "a taken outcome counts while it is written"
    );
    assert!(children.take_outcomes().outcomes().is_empty(), "taken once");
    drop(delivery);
    assert!(
        children.reserve(run(5)).is_ok(),
        "a written outcome frees its place"
    );
}

#[test]
fn outcomes_are_taken_in_the_order_kept() {
    let children = Children::new(CancelToken::new());
    let [first, second, third] = [1, 2, 3].map(|n| bound(&children, n));
    third.commit(completed("third"));
    first.commit(completed("first"));
    second.commit(completed("second"));

    let delivery = children.take_outcomes();

    let sessions: Vec<SessionId> = delivery
        .outcomes()
        .iter()
        .map(|outcome| outcome.session)
        .collect();
    assert_eq!(sessions, [session(3), session(1), session(2)]);
}

#[test]
fn the_message_names_each_child() {
    const HEADER: &str = "[Pandra] Detached runs that you started have ended. `pandra session wait SESSION` prints a run's whole answer.\n\n";
    let named: SessionName = "rev".parse().expect("a name");
    let long = "a".repeat(1999);
    let rows: [(&str, Vec<ChildOutcome>, String); 5] = [
        (
            "a completed named child with a two-line answer",
            vec![ChildOutcome {
                session: session(1),
                name: Some(named),
                ending: completed("LGTM\nOne nit."),
            }],
            format!(
                "{HEADER}- 000000000000000000000000000000f1 (rev): completed, exit code 0\n  > LGTM\n  > One nit."
            ),
        ),
        (
            "an interrupted child with no exit code and no text",
            vec![ChildOutcome {
                session: session(2),
                name: None,
                ending: ChildEnding::interrupted(),
            }],
            format!("{HEADER}- 000000000000000000000000000000f2: interrupted, no exit code"),
        ),
        (
            "a failed child whose text is an error message, after another child",
            vec![
                ChildOutcome {
                    session: session(1),
                    name: None,
                    ending: completed("ok"),
                },
                ChildOutcome {
                    session: session(3),
                    name: None,
                    ending: ChildEnding {
                        outcome: Outcome::Failed,
                        exit_code: Some(1),
                        text: Some("the harness failed".to_owned()),
                        text_bytes: 18,
                    },
                },
            ],
            format!(
                "{HEADER}- 000000000000000000000000000000f1: completed, exit code 0\n  > ok\n- 000000000000000000000000000000f3: failed, exit code 1\n  > the harness failed"
            ),
        ),
        (
            "a text cut before a character across the bound",
            vec![ChildOutcome {
                session: session(4),
                name: None,
                ending: ChildEnding {
                    text_bytes: 2001,
                    ..completed(&long)
                },
            }],
            format!(
                "{HEADER}- 000000000000000000000000000000f4: completed, exit code 0\n  > {long}\n  > [cut after 1999 of 2001 bytes]"
            ),
        ),
        (
            "a structured answer's JSON text",
            vec![ChildOutcome {
                session: session(5),
                name: None,
                ending: completed(r#"{"verdict":"ok"}"#),
            }],
            format!(
                "{HEADER}- 000000000000000000000000000000f5: completed, exit code 0\n  > {{\"verdict\":\"ok\"}}"
            ),
        ),
    ];
    for (name, outcomes, expected) in rows {
        assert_eq!(outcome_message(&outcomes), expected, "{name}");
    }
}

#[test]
fn cut_text_keeps_whole_characters_within_the_bound() {
    let rows = [
        ("under", "a".repeat(1999), "a".repeat(1999), 1999),
        ("at", "a".repeat(2000), "a".repeat(2000), 2000),
        ("one past", "a".repeat(2001), "a".repeat(2000), 2001),
        (
            "a 4-byte character across the bound",
            format!("{}\u{1d11e}b", "a".repeat(1998)),
            "a".repeat(1998),
            2003,
        ),
    ];
    for (name, text, cut, bytes) in rows {
        assert_eq!(cut_text(&text), (cut, bytes), "{name}");
    }
}
