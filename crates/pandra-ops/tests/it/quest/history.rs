//! `quest wait` with `history`: every turn of every step and check of the quest, of every
//! attempt, in the order the turns started.

use std::time::Duration;

use pandra_ops::{QuestWaitRequest, quest_wait};
use pandra_protocol::{QuestEvent, QuestTurn, RecordedQuestEvent};
use pandra_test_support::Reply;
use serde_json::json;

use crate::common::guild::GuildFixture;

use super::{checks_fixture, list, quest, quest_fixture, request};

/// A quest `change` whose step `implement` is checked by `style`.
pub(super) const CHECKED: &str = r#"[[steps]]
name = "implement"
member = "writer"
prompt = "Implement: ${{ quest.prompt }}"

[[steps.checks]]
name = "style"
member = "writer"
prompt = "Style: ${{ steps.previous.output }}"
"#;

/// The guild of [`CHECKED`], whose check `style` asks for a change once, then approves with the
/// finding `STYLE-NOTE`.
pub(super) async fn checked_fixture() -> GuildFixture {
    checks_fixture(
        &[
            (
                "Style: Draft.",
                Reply::Structured(json!({
                    "approved": false,
                    "findings": [{"priority": 1, "message": "Rename x."}],
                    "notes": "",
                })),
            ),
            (
                "Style: Fixed.",
                Reply::Structured(json!({
                    "approved": true,
                    "findings": [{"priority": 3, "message": "STYLE-NOTE"}],
                    "notes": "",
                })),
            ),
        ],
        "change",
        CHECKED,
        &[],
    )
    .await
}

/// A wait for `quest` that asks for its history.
pub(super) fn wait(quest: &str) -> QuestWaitRequest {
    QuestWaitRequest {
        quest: quest.to_owned(),
        timeout: None,
        history: true,
    }
}

/// Each turn's step, the step it checks, and its number.
fn turns(history: &[QuestTurn]) -> Vec<(&str, Option<&str>, u32)> {
    history
        .iter()
        .map(|turn| (turn.step.as_str(), turn.check_of.as_deref(), turn.turn))
        .collect()
}

#[tokio::test]
async fn a_wait_gives_every_turn_with_history() {
    let fixture = checked_fixture().await;
    let mut ran = quest(&fixture.context(), request("change")).await;
    let id = ran
        .outcome
        .result
        .quest_id
        .expect("the quest's ID")
        .to_string();
    drop(ran.outcome.hold.take());

    let waited = quest_wait(&fixture.context(), wait(&id))
        .await
        .expect("the quest")
        .document;

    let history = waited.history.expect("the history");
    assert_eq!(
        turns(&history),
        [
            ("implement", None, 1),
            ("style", Some("implement"), 1),
            ("implement", None, 2),
            ("style", Some("implement"), 2),
        ]
    );
    let last = history.last().and_then(|turn| turn.answer.as_ref());
    let message = last
        .and_then(|answer| answer.data.as_ref())
        .and_then(|data| data.pointer("/findings/0/message"));
    assert_eq!(message, Some(&json!("STYLE-NOTE")));
    for turn in &history {
        assert!(
            turn.ended_at.is_some_and(|ended| turn.started_at <= ended),
            "{turn:?}"
        );
    }
    let without = quest_wait(
        &fixture.context(),
        QuestWaitRequest {
            history: false,
            ..wait(&id)
        },
    )
    .await
    .expect("the quest")
    .document;
    assert_eq!(without.history, None);
}

#[tokio::test]
async fn a_timed_out_wait_gives_the_turns_so_far() {
    let fixture = quest_fixture().await;
    let id = list::id(0x41);
    let line = |event: QuestEvent| {
        serde_json::to_string(&RecordedQuestEvent {
            event,
            recorded_at: "2026-11-28T06:12:04Z".parse().expect("a time"),
        })
        .expect("JSON")
    };
    let lines = [
        line(QuestEvent::Quest {
            name: "change".to_owned(),
            id,
            attempt: 1,
            workspace: "/nowhere/app".to_owned(),
        }),
        line(QuestEvent::Step {
            step: "implement".to_owned(),
            check_of: None,
            member: Some("writer".to_owned()),
            run: None,
            turn: 1,
        }),
    ];
    let _hold = list::create(&fixture, &list::ours(&fixture, id, 1), &lines);

    let waited = quest_wait(
        &fixture.context(),
        QuestWaitRequest {
            timeout: Some(Duration::ZERO),
            ..wait(&id.to_string())
        },
    )
    .await
    .expect("the quest")
    .document;

    assert!(waited.running);
    assert_eq!(waited.answer, None);
    let history = waited.history.expect("the history");
    assert_eq!(turns(&history), [("implement", None, 1)]);
    assert_eq!(history[0].result, None);
}
