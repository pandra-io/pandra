//! The order of a step's checks: each starts once the checks it needs approve, a check that does
//! not run again still waits for its own needs, and a check's message is built when it starts.

use pandra_ops::{QuestRequest, RemoveOnExit};
use pandra_protocol::{ErrorCode, Event, Outcome, QuestNotice};
use pandra_test_support::{Reply, Scenario};
use serde_json::json;

use super::super::steps::ROUTE;
use crate::common::guild::GuildFixture;

use super::super::{
    Ran, SENT_BACK, checks_fixture, quest, quest_fixture_playing, quest_interrupted_on, request,
};
use super::{approved, refused, result_of, runs, text};

/// A quest `change` whose step `implement` has the checks `tests`, which runs after every
/// send-back, `docs`, `simplify` after `tests`, `code` after `simplify`, and `security` after
/// `simplify` and `docs`.
const ORDERED: &str = r#"[[steps]]
name = "implement"
member = "writer"
prompt = "Implement: ${{ quest.prompt }}"

[[steps.checks]]
name = "tests"
member = "writer"
rerun = "always"
prompt = "Tests: ${{ steps.previous.output }}"

[[steps.checks]]
name = "docs"
member = "writer"
prompt = "Docs: ${{ steps.previous.output }}"

[[steps.checks]]
name = "simplify"
member = "writer"
needs = ["tests"]
prompt = "Simplify: ${{ steps.previous.output }}"

[[steps.checks]]
name = "code"
member = "writer"
needs = ["simplify"]
prompt = "Code: ${{ steps.previous.output }}"

[[steps.checks]]
name = "security"
member = "writer"
needs = ["simplify", "docs"]
prompt = "Security: ${{ steps.previous.output }}"
"#;

/// A guild whose quest `change` has the quest file `quest`: a send-back is answered with the fix of the first finding
/// of `fixes` it holds, `implement` answers "Draft.", and a check answers with the first of
/// `replies` its prompt holds, otherwise approves.
async fn ordered(fixes: &[(&str, &str)], replies: &[(&str, Reply)], quest: &str) -> GuildFixture {
    let mut all: Vec<(&str, Reply)> = fixes
        .iter()
        .map(|&(finding, fix)| (finding, text(fix)))
        .collect();
    all.push(("Implement: ", text("Draft.")));
    all.extend(replies.iter().cloned());
    for check in ["Tests: ", "Docs: ", "Simplify: ", "Code: ", "Security: "] {
        all.push((check, approved(&json!([]))));
    }
    let fixture = quest_fixture_playing(&Scenario::choosing(&all)).await;
    fixture.write_guild(&fixture.write_quest("change", quest));
    fixture.lock().await;
    fixture
}

/// The runs of each round, sorted within the round, which starts with a run of `implement`.
fn rounds(ran: &Ran) -> Vec<Vec<(String, u32)>> {
    let mut rounds: Vec<Vec<(String, u32)>> = Vec::new();
    for run in runs(ran) {
        if run.0 == "implement" {
            rounds.push(Vec::new());
        }
        rounds.last_mut().expect("implement runs first").push(run);
    }
    for round in &mut rounds {
        round.sort();
    }
    rounds
}

/// `runs` as `rounds` gives them.
fn round(runs: &[(&str, u32)]) -> Vec<(String, u32)> {
    runs.iter()
        .map(|&(name, turn)| (name.to_owned(), turn))
        .collect()
}

/// Where in the events the run of `check` at `turn` started.
fn started(ran: &Ran, check: &str, turn: u32) -> usize {
    ran.events
        .iter()
        .position(|event| {
            matches!(event, Event::Quest(QuestNotice::RunStarted { step, turn: at, .. })
                if step == check && *at == turn)
        })
        .unwrap_or_else(|| panic!("{check} started at turn {turn}: {:?}", ran.events))
}

/// Where in the events the `nth` verdict of `check`, from 1, was reported.
fn verdict_at(ran: &Ran, name: &str, nth: usize) -> usize {
    ran.events
        .iter()
        .enumerate()
        .filter(|(_, event)| {
            matches!(event, Event::Quest(QuestNotice::Verdict { check, .. }) if check == name)
        })
        .nth(nth - 1)
        .unwrap_or_else(|| panic!("verdict {nth} of {name}: {:?}", ran.events))
        .0
}

/// The messages that sent the step back.
fn send_backs(fixture: &GuildFixture) -> Vec<String> {
    fixture
        .prompts()
        .into_iter()
        .filter(|prompt| prompt.starts_with(SENT_BACK))
        .collect()
}

/// The block of a send-back message for `check`, which asked for `finding`.
fn block(check: &str, finding: &str) -> String {
    format!(
        "\n\n## {check}\n{}",
        json!({ "approved": false, "findings": [{ "priority": 1, "message": finding }], "notes": "" })
    )
}

#[tokio::test]
async fn a_check_that_asks_for_changes_holds_back_those_that_need_it() {
    let fixture = ordered(
        &[("Write docs.", "Fixed docs.")],
        &[("Docs: Draft.", refused("Write docs."))],
        ORDERED,
    )
    .await;

    let ran = quest(&fixture.context(), request("change")).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    // `security` waits for `docs`, though `simplify`, its other need, approved; the next round
    // runs `tests` again, `docs`, and `security` for the first time.
    assert_eq!(
        rounds(&ran),
        [
            round(&[
                ("code", 1),
                ("docs", 1),
                ("implement", 1),
                ("simplify", 1),
                ("tests", 1)
            ]),
            round(&[("docs", 2), ("implement", 2), ("security", 1), ("tests", 2)]),
        ]
    );
    assert_eq!(
        send_backs(&fixture),
        [format!("{SENT_BACK}{}", block("docs", "Write docs."))]
    );
    // Each check starts once the checks it needs approved in its round.
    assert!(verdict_at(&ran, "tests", 1) < started(&ran, "simplify", 1));
    assert!(verdict_at(&ran, "simplify", 1) < started(&ran, "code", 1));
    assert!(verdict_at(&ran, "docs", 2) < started(&ran, "security", 1));
    // `implement`, and a session of each check's own.
    assert_eq!(fixture.sessions(), 6);

    // `security` waits for `simplify` too, though `docs`, its other need, approved.
    let fixture = ordered(
        &[("Inline the helper.", "Inlined.")],
        &[("Simplify: Draft.", refused("Inline the helper."))],
        ORDERED,
    )
    .await;

    let ran = quest(&fixture.context(), request("change")).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    assert_eq!(
        rounds(&ran),
        [
            round(&[("docs", 1), ("implement", 1), ("simplify", 1), ("tests", 1)]),
            round(&[
                ("code", 1),
                ("implement", 2),
                ("security", 1),
                ("simplify", 2),
                ("tests", 2)
            ]),
        ]
    );
}

#[tokio::test]
async fn a_need_that_does_not_run_again_still_waits_for_its_own_needs() {
    let fixture = ordered(
        &[("Fix code.", "Fixed code."), ("Fix tests.", "Fixed tests.")],
        &[
            ("Code: Draft.", refused("Fix code.")),
            ("Tests: Fixed code.", refused("Fix tests.")),
        ],
        ORDERED,
    )
    .await;

    let ran = quest(&fixture.context(), request("change")).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    // In the second round `code` waits for `tests` through `simplify`, which approved before.
    assert_eq!(
        rounds(&ran),
        [
            round(&[
                ("code", 1),
                ("docs", 1),
                ("implement", 1),
                ("security", 1),
                ("simplify", 1),
                ("tests", 1)
            ]),
            round(&[("implement", 2), ("tests", 2)]),
            round(&[("code", 2), ("implement", 3), ("tests", 3)]),
        ]
    );
    assert_eq!(
        send_backs(&fixture),
        [
            format!("{SENT_BACK}{}", block("code", "Fix code.")),
            format!("{SENT_BACK}{}", block("tests", "Fix tests.")),
        ]
    );
}

#[tokio::test]
async fn an_earlier_refusal_stays_in_the_failure() {
    let fixture = ordered(
        &[("Fix code.", "Fixed code.")],
        &[
            ("Code: Draft.", refused("Fix code.")),
            ("Tests: Fixed code.", refused("Fix tests.")),
        ],
        &ORDERED.replace(
            "prompt = \"Implement",
            "max-retries = 1\nprompt = \"Implement",
        ),
    )
    .await;

    let ran = quest(&fixture.context(), request("change")).await;

    let error = ran.error().expect("the checks failed the quest");
    assert_eq!(error.code, ErrorCode::QuestChecksFailed, "{error:?}");
    assert_eq!(
        error.message,
        "the checks of step implement did not approve: tests, code"
    );
    let output = |finding: &str| json!({ "approved": false, "findings": [{ "priority": 1, "message": finding }], "notes": "" });
    assert_eq!(
        error.details,
        Some(json!({
            "checks": [
                { "name": "tests", "output": output("Fix tests.") },
                { "name": "code", "output": output("Fix code.") },
            ],
            "not_started": [],
        }))
    );
}

/// A quest `route` whose step `implement` answers a route and is never sent back, checked by
/// `first`, `waits` after it, whose prompt names a field the route lacks, `after` after `waits`,
/// and `other`.
const WAITS: &str = r#"[[steps]]
name = "implement"
member = "writer"
output-schema = "schemas/route.json"
max-retries = 0
prompt = "Implement: ${{ quest.prompt }}"

[[steps.checks]]
name = "first"
member = "writer"
prompt = "First: ${{ steps.previous.output }}"

[[steps.checks]]
name = "waits"
member = "writer"
needs = ["first"]
prompt = "Waits: ${{ steps.implement.output.size }}"

[[steps.checks]]
name = "after"
member = "writer"
needs = ["waits"]
prompt = "After: ${{ steps.previous.output }}"

[[steps.checks]]
name = "other"
member = "writer"
prompt = "Other: ${{ steps.previous.output }}"
"#;

/// A guild whose quest is [`WAITS`], where `first` answers `first` and `other` answers `other`.
async fn waiting(first: Reply, other: Reply) -> GuildFixture {
    let fixture = quest_fixture_playing(&Scenario::choosing(&[
        ("Implement: ", Reply::Structured(json!({ "route": "x" }))),
        ("First: ", first),
        ("Other: ", other),
    ]))
    .await;
    fixture.write_schema("route", "route.json", ROUTE);
    fixture.write_guild(&fixture.write_quest("route", WAITS));
    fixture.lock().await;
    fixture
}

#[tokio::test]
async fn a_check_s_message_is_built_when_it_starts() {
    // A check that never starts fails nothing with the field its prompt names.
    let fixture = waiting(refused("Rename x."), approved(&json!([]))).await;

    let ran = quest(&fixture.context(), request("route")).await;

    let error = ran.error().expect("the checks failed the quest");
    assert_eq!(error.code, ErrorCode::QuestChecksFailed, "{error:?}");
    assert_eq!(
        error.message,
        "the checks of step implement did not approve: first; waits, after never started"
    );
    assert_eq!(
        error
            .details
            .as_ref()
            .map(|details| &details["not_started"]),
        Some(&json!(["waits", "after"]))
    );

    // Once it starts, the field fails the quest, and the check still running is interrupted
    // and removed with the quest's runs.
    let fixture = waiting(approved(&json!([])), Reply::UntilInterrupt).await;

    let ran = quest(
        &fixture.context(),
        QuestRequest {
            remove: RemoveOnExit::Remove,
            ..request("route")
        },
    )
    .await;

    let error = ran.error().expect("no size");
    assert_eq!(error.code, ErrorCode::QuestFieldMissing, "{error:?}");
    assert_eq!(
        result_of(&ran, "other").map(|result| result.outcome),
        Some(Outcome::Interrupted),
        "{:?}",
        ran.events
    );
    assert_eq!(fixture.sessions(), 0);
}

/// A quest `pair` of one step, `implement`, whose checks `waits` and `also` both need its check
/// `first`.
const PAIR: &str = r#"[[steps]]
name = "implement"
member = "writer"
prompt = "Implement: ${{ quest.prompt }}"

[[steps.checks]]
name = "first"
member = "writer"
prompt = "First: ${{ steps.previous.output }}"

[[steps.checks]]
name = "waits"
member = "writer"
needs = ["first"]
prompt = "Waits: ${{ steps.previous.output }}"

[[steps.checks]]
name = "also"
member = "writer"
needs = ["first"]
prompt = "Also: ${{ steps.previous.output }}"
"#;

/// Runs [`PAIR`], where every check approves, interrupted on the first event `when` matches.
async fn interrupted_pair(when: fn(&Event) -> bool) -> Ran {
    let fixture = checks_fixture(
        &[
            ("First: ", approved(&json!([]))),
            ("Waits: ", approved(&json!([]))),
            ("Also: ", approved(&json!([]))),
        ],
        "pair",
        PAIR,
        &[],
    )
    .await;
    quest_interrupted_on(&fixture, "pair", when).await
}

#[tokio::test]
async fn an_interrupt_as_a_need_approves_starts_nothing_more() {
    let ran = interrupted_pair(|event| {
        matches!(event, Event::Quest(QuestNotice::Verdict { check, .. }) if check == "first")
    })
    .await;

    // The checks left waiting neither start nor count as approved: the quest is interrupted.
    assert_eq!(ran.outcome.exit_code(), 130, "{:?}", ran.events);
    assert_eq!(
        runs(&ran),
        round(&[("implement", 1), ("first", 1)]),
        "{:?}",
        ran.events
    );
}

#[tokio::test]
async fn an_interrupt_as_a_released_check_starts_starts_no_other() {
    // Both dependents are released together; the interrupt comes as the first of them starts.
    let ran = interrupted_pair(|event| {
        matches!(event, Event::Quest(QuestNotice::RunStarted { step, .. }) if step == "waits" || step == "also")
    })
    .await;

    assert_eq!(ran.outcome.exit_code(), 130, "{:?}", ran.events);
    let dependents = runs(&ran)
        .into_iter()
        .filter(|(step, _)| step == "waits" || step == "also")
        .count();
    assert_eq!(dependents, 1, "{:?}", ran.events);
}
